//! Store-side authenticated-session text boundary. No protocol types, raw
//! addresses, account credentials, history downloads or network effects here.
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::{
    ConversationId, Error, Result, Store,
    conversation_identity::next_allocated_conversation,
    inbound::{self, InboundText},
};

pub mod compose_drafts;
pub mod contacts;
pub mod device_echo;
pub mod find;
pub mod group_create;
pub mod group_details;
mod group_device_echo;
pub mod group_mentions;
pub mod groups;
pub mod inbox_settings;
pub mod lifecycle;
mod link_preview_text;
pub mod link_previews;
pub mod locations;
pub mod media;
pub mod notifications;
pub mod outgoing_reactions;
pub mod own_forward;
pub mod own_mutations;
pub mod polls;
pub mod reaction_details;
pub mod read_receipt;
pub mod receipts;
pub mod relations;
pub(crate) mod self_chat;
pub mod send_review;
pub mod stars;
pub mod unread;

pub const MAX_BATCH: usize = 400;
pub const MAX_PAYLOAD: usize = 4 * 1024 * 1024;
const MAX_ROUTES: usize = 256;

pub type Scope = [u8; 32];

#[derive(Clone, PartialEq, Eq)]
pub struct GroupAuthor {
    pub actor: Scope,
    pub label: Option<String>,
    // A projection hint only. Store authorization and the worker verify
    // the exact received group message again before any linked send.
    pub replyable: bool,
}

pub struct LinkedText {
    pub peer: Scope,
    pub event: Scope,
    pub route: Vec<u8>,
    pub label: String,
    pub group_author: Option<GroupAuthor>,
    pub mentioned_you: bool,
    pub attachment: Option<media::DeclaredMedia>,
    pub poll: Option<polls::Definition>,
    pub location: Option<locations::Coordinates>,
    pub link_preview: Option<link_previews::Preview>,
    pub reference: Option<relations::Reference>,
    pub direct_echo: Option<device_echo::DirectEcho>,
    pub group_echo: Option<Scope>,
    pub at_ms: i64,
    pub body: String,
}

#[derive(PartialEq, Eq)]
pub struct LinkedChat {
    pub conversation: ConversationId,
    pub scope: Scope,
    pub peer: Scope,
    pub label: String,
    pub group: Option<groups::GroupFacts>,
}

pub struct LinkedCommit {
    pub chats: Vec<LinkedChat>,
    // Only newly committed media, never an existing or a replayed message.
    // These opaque keys authorize no network effect by themselves.
    pub new_media: Vec<(Scope, Scope)>,
    // Newly committed ordinary received direct/group polls, never replays.
    pub new_vote_polls: Vec<(Scope, Scope)>,
    pub reaction_chats: Vec<ConversationId>,
    pub lifecycle: Vec<lifecycle::Delta>,
    // Bodyless, scoped notices only for newly committed, non-revoked input.
    pub arrivals: Vec<notifications::Arrival>,
}

pub(crate) fn label_valid(s: &str) -> bool {
    s.len() <= 120
        && s.trim() == s
        && !s.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

pub(crate) fn validate(
    account: &Scope,
    rows: &[LinkedText],
    reactions: &[relations::Reaction],
    events: &[lifecycle::Event],
) -> Result<()> {
    if *account == [0; 32]
        || rows.len() > MAX_BATCH
        || reactions.len() > MAX_BATCH
        || events.len() > MAX_BATCH
        || !(1..=MAX_BATCH).contains(&(rows.len() + reactions.len() + events.len()))
        || !reactions
            .iter()
            .all(|row| row.peer != *account && relations::valid_reaction(row))
        || !events.iter().all(|event| {
            event.valid()
                && (event.peer != *account || (event.own && !event.group && !event.device_revoke))
        })
    {
        return Err(Error::Invalid("linked text batch"));
    }
    let mut bytes = 0usize;
    for row in rows {
        if row.peer == [0; 32]
            || row.event == [0; 32]
            || match (row.direct_echo, row.group_echo) {
                (None, None) => !(29..=96).contains(&row.route.len()),
                (Some(echo), None) => !echo.valid(account, row),
                (None, Some(target)) => !group_device_echo::valid(account, row, target),
                (Some(_), Some(_)) => true,
            }
            || !label_valid(&row.label)
            || (row.peer == *account
                && (row.label != self_chat::TITLE
                    || row.group_author.is_some()
                    || row.attachment.is_some()
                    || row.poll.is_some()
                    || row.location.is_some()
                    || row.link_preview.is_some()
                    || row.reference.is_some()))
            || row.group_author.as_ref().is_some_and(|a| {
                a.actor == [0; 32]
                    || a.replyable
                    || !row.label.is_empty()
                    || a.label
                        .as_ref()
                        .is_some_and(|label| label.is_empty() || !label_valid(label))
            })
            || (row.mentioned_you
                && (row.peer == *account
                    || row.group_author.is_none()
                    || row.direct_echo.is_some()
                    || row.group_echo.is_some()
                    || row.attachment.is_some()
                    || row.poll.is_some()
                    || row.location.is_some()
                    || row.link_preview.is_some()
                    || !row
                        .reference
                        .as_ref()
                        .is_some_and(|r| !r.forwarded && r.quote.is_none())))
            || row.attachment.is_some_and(|a| {
                !a.valid(!row.body.is_empty())
                    || (matches!(
                        a.kind,
                        media::MediaKind::StickerWebp | media::MediaKind::VideoMp4
                    ) && !row.reference.as_ref().is_some_and(|reference| {
                        reference.quote.is_none() && reference.reply_capsule.is_none()
                    }))
            })
            || row.poll.as_ref().is_some_and(|poll| {
                !poll.valid()
                    || !row.body.is_empty()
                    || row.attachment.is_some()
                    || !row.reference.as_ref().is_some_and(|reference| {
                        reference.reply_capsule.is_none()
                            && reference.quote.is_none()
                            && !reference.forwarded
                    })
            })
            || row.location.is_some_and(|location| {
                !location.valid()
                    || !row.body.is_empty()
                    || row.attachment.is_some()
                    || row.poll.is_some()
                    || !row.reference.as_ref().is_some_and(|r| {
                        r.reply_capsule.is_none() && r.quote.is_none() && !r.forwarded
                    })
            })
            || (row.poll.is_none()
                && row.location.is_none()
                && !(row.attachment.is_some() && row.body.is_empty())
                && crate::validate_message_text(&row.body).is_err())
            || row.link_preview.as_ref().is_some_and(|preview| {
                row.attachment.is_some()
                    || row.poll.is_some()
                    || row.location.is_some()
                    || !preview.belongs_to(&row.body)
                    || !row
                        .reference
                        .as_ref()
                        .is_some_and(|r| !r.forwarded && r.quote.is_none())
            })
            || row.reference.as_ref().is_some_and(|r| {
                !relations::valid_reference(r)
                    || (row.attachment.is_some() && r.reply_capsule.is_some())
            })
            || row.at_ms <= 0
        {
            return Err(Error::Invalid("linked text input"));
        }
        let author_size = row
            .group_author
            .as_ref()
            .map_or(0, |a| 32 + a.label.as_ref().map_or(0, String::len));
        let reference_size = row
            .reference
            .as_ref()
            .map_or(0, |r| 69 + r.reply_capsule.as_ref().map_or(0, Vec::len));
        bytes = bytes
            .checked_add(
                row.body.len()
                    + row.route.len()
                    + row.label.len()
                    + 100
                    + if row.direct_echo.is_some_and(|echo| echo.lid.is_some())
                        || row.group_echo.is_some()
                    {
                        64
                    } else {
                        0
                    }
                    + author_size
                    + reference_size
                    + row.poll.as_ref().map_or(0, polls::Definition::charge)
                    + row.location.map_or(0, |_| 8)
                    + row
                        .link_preview
                        .as_ref()
                        .map_or(0, link_previews::Preview::charge),
            )
            .filter(|n| *n <= MAX_PAYLOAD)
            .ok_or(Error::Invalid("linked text payload limit"))?;
    }
    if bytes + reactions.len() * 160 + events.iter().map(lifecycle::Event::charge).sum::<usize>()
        > MAX_PAYLOAD
    {
        return Err(Error::Invalid("linked reaction payload limit"));
    }
    Ok(())
}

fn lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut out, "{byte:02x}").expect("formatting a String cannot fail");
    }
    out
}

fn persist_route(
    tx: &Transaction<'_>,
    account: &Scope,
    peer: &Scope,
    supplied: &str,
    capsule: &[u8],
    group: bool,
) -> Result<LinkedChat> {
    let own = account == peer;
    if own && (group || supplied != self_chat::TITLE) {
        return Err(Error::MissingReference);
    }
    let prior = tx
        .query_row(
            "SELECT r.account_scope,c.id,c.label,r.kind
         FROM whatsapp_text_routes r JOIN conversations c ON c.id=r.conversation_id
         WHERE r.peer=?1",
            [peer],
            |r| {
                Ok((
                    r.get::<_, Scope>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    if let Some((owner, conversation, label, is_group)) = prior {
        if owner != *account || is_group != group || (own && label != self_chat::TITLE) {
            return Err(Error::Conflict);
        }
        return Ok(LinkedChat {
            conversation,
            scope: *account,
            peer: *peer,
            label,
            group: if group {
                Some(groups::facts(tx, account, peer)?)
            } else {
                None
            },
        });
    }
    if tx.query_row("SELECT count(*) FROM whatsapp_text_routes", [], |r| {
        r.get::<_, usize>(0)
    })? >= MAX_ROUTES
    {
        return Err(Error::Invalid("linked chat limit"));
    }
    let conversation =
        next_allocated_conversation(tx)?.ok_or(Error::Invalid("linked chat identity space"))?;
    let facts = if group {
        Some(groups::facts(tx, account, peer)?)
    } else {
        None
    };
    let label = if own {
        self_chat::TITLE.to_owned()
    } else if let Some(group) = &facts {
        groups::group_title(group, conversation)
    } else if supplied.is_empty() {
        format!("WhatsApp chat #{conversation}")
    } else {
        format!("{supplied} · WhatsApp #{conversation}")
    };
    tx.execute(
        "INSERT INTO conversations(id,label) VALUES(?1,?2)",
        params![conversation, label],
    )?;
    tx.execute(
        "INSERT INTO whatsapp_text_routes(peer,account_scope,conversation_id,route,kind) VALUES(?1,?2,?3,?4,?5)",
        params![peer,account,conversation,capsule,group],
    )?;
    Ok(LinkedChat {
        conversation,
        scope: *account,
        peer: *peer,
        label,
        group: facts,
    })
}

impl Store {
    /// One durable commit for the entire projected SDK batch. Sequences are a
    /// private DB indexing detail; dedup identity is the exact keyed source
    /// triple supplied by the session, including its authenticated account.
    pub(crate) fn ingest_whatsapp_text(
        &mut self,
        account: Scope,
        rows: Vec<LinkedText>,
        reactions: Vec<relations::Reaction>,
        events: Vec<lifecycle::Event>,
        notices: Option<notifications::Window>,
    ) -> Result<LinkedCommit> {
        validate(&account, &rows, &reactions, &events)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = std::collections::BTreeMap::new();
        let mut new_media = Vec::new();
        let mut new_polls = Vec::new();
        let mut lifecycle = Vec::new();
        let mut notify = Vec::new();
        for row in rows {
            if let Some(target) = row.group_echo {
                if let Some((chat, delta)) = group_device_echo::record(&tx, &account, row, target)?
                {
                    lifecycle.extend(delta);
                    changed.insert(chat.conversation, chat);
                }
                continue; // No group receive/unread/receipt/notification event.
            }
            if let Some(echo) = row.direct_echo {
                if let Some((chat, delta)) = device_echo::record(&tx, &account, row, echo)? {
                    lifecycle.extend(delta);
                    changed.insert(chat.conversation, chat);
                }
                continue; // Never an incoming row, unread or notification.
            }
            if row.peer == account {
                if let Some((chat, delta)) = self_chat::record(&tx, &account, row)? {
                    lifecycle.extend(delta);
                    changed.insert(chat.conversation, chat);
                }
                continue; // No peer inbound row, unread, notification, or receipt.
            }
            let is_group = row.group_author.is_some();
            let chat = persist_route(&tx, &account, &row.peer, &row.label, &row.route, is_group)?;
            let stream = format!(
                "{}/{}",
                if is_group {
                    "/whatsapp-group-in/v1"
                } else {
                    "/whatsapp-in/v1"
                },
                lower_hex(&row.peer)
            );
            let event = lower_hex(&row.event);
            let earlier = tx
                .query_row(
                    "SELECT sequence FROM inbound_events WHERE stream_key=?1 AND event_key=?2",
                    params![stream, event],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?;
            let sequence = match earlier {
                Some(existing) => existing,
                None => inbound::read_cursor(&tx, &stream)?
                    .checked_add(1)
                    .ok_or(Error::InboundLedger)?,
            };
            let attachment = row.attachment.map(|declared| media::ReceivedMedia {
                declared,
                has_caption: !row.body.is_empty(),
            });
            let cmd = InboundText {
                stream_key: &stream,
                sequence,
                event_key: &event,
                conversation: chat.conversation,
                text: if row.location.is_some() {
                    locations::MARKER
                } else if row.poll.is_some() {
                    polls::MARKER
                } else if attachment.is_some_and(|m| !m.has_caption) {
                    media::NO_CAPTION_MARKER
                } else {
                    &row.body
                },
                reply_to: None,
                created_ms: row.at_ms,
            };
            let saved = if row.location.is_some() {
                inbound::append_location_in_transaction(&tx, cmd)?
            } else if row.poll.is_some() {
                inbound::append_poll_in_transaction(&tx, cmd)?
            } else if let Some(media) = attachment {
                inbound::append_metadata_in_transaction(&tx, cmd, media.has_caption)?
            } else {
                inbound::append_in_transaction(&tx, cmd)?
            };
            let (message, applied) = match saved {
                crate::InboundReceipt::Applied(id) => (id, true),
                crate::InboundReceipt::Replayed(id) => (id, false),
            };
            if let Some(author) = &row.group_author {
                groups::attest_author(&tx, chat.conversation, message, author, applied)?;
            }
            media::attest(&tx, chat.conversation, message, attachment, applied)?;
            polls::attest(&tx, chat.conversation, message, row.poll.as_ref(), applied)?;
            locations::attest(&tx, chat.conversation, message, row.location, applied)?;
            relations::attest(
                &tx,
                chat.conversation,
                message,
                row.reference.as_ref(),
                applied,
            )?;
            if applied {
                let revoked = if let Some(reference) = &row.reference {
                    let arrival = lifecycle::Arrival {
                        chat: chat.conversation,
                        message,
                        target: reference.identity,
                        created_ms: row.at_ms,
                        body: cmd.text,
                        media: if row.poll.is_some() || row.location.is_some() {
                            Some(false)
                        } else {
                            attachment.map(|m| m.has_caption)
                        },
                    };
                    if let Some(delta) =
                        lifecycle::on_arrival(&tx, &account, &row.peer, is_group, arrival)?
                    {
                        lifecycle.push(delta);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !revoked && row.mentioned_you {
                    // This exact ledger receipt was just created. A replay
                    // never supplies or rewrites a mention on an old row.
                    group_mentions::attach(&tx, chat.conversation, message)?;
                }
                if !revoked && let Some(preview) = row.link_preview.as_ref() {
                    let source = row.reference.as_ref().ok_or(Error::InboundLedger)?;
                    link_previews::attach(
                        &tx,
                        chat.conversation,
                        message,
                        source.identity,
                        row.group_author.as_ref().map(|author| author.actor),
                        preview,
                    )?;
                }
                if !revoked
                    && attachment.is_some_and(|m| {
                        m.declared
                            .byte_size
                            .is_some_and(|n| m.declared.kind.supported_copy(n))
                    })
                {
                    new_media.push((row.peer, row.event, chat.conversation, message));
                }
                if !revoked && row.poll.is_some() {
                    new_polls.push((row.peer, row.event, chat.conversation, message));
                }
                if !revoked
                    && row.location.is_none()
                    && notices.is_some_and(|window| window.includes(row.at_ms))
                {
                    notify.push(notifications::Arrival {
                        chat: chat.conversation,
                        message,
                        peer: row.peer,
                        group: is_group,
                    });
                }
                changed.insert(chat.conversation, chat);
            }
        }
        lifecycle.extend(lifecycle::apply(&tx, &account, events)?);
        let reaction_chats = relations::apply(&tx, &account, reactions)?;
        let lifecycle = lifecycle
            .into_iter()
            .map(|change| ((change.chat, change.message), change))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_values()
            .collect();
        let mut added = Vec::new();
        for (peer, event, chat, message) in new_media {
            if !lifecycle::revoked(&tx, chat, message)? {
                added.push((peer, event));
            }
        }
        let mut new_vote_polls = Vec::new();
        for (peer, event, chat, message) in new_polls {
            if !lifecycle::revoked(&tx, chat, message)? {
                new_vote_polls.push((peer, event));
            }
        }
        let mut arrivals = Vec::new();
        if let Some(window) = notices {
            let mut examined = std::collections::BTreeMap::new();
            // Most recent committed first; do not make the optional alert
            // path prevent committing a valid inbound message.
            for item in notify.into_iter().rev() {
                if arrivals.len() == notifications::LIMIT {
                    break;
                }
                if lifecycle::revoked(&tx, item.chat, item.message).unwrap_or(true) {
                    continue;
                }
                if *examined.entry(item.chat).or_insert_with(|| {
                    notifications::allowed(&tx, &account, item, window.observed_ms).unwrap_or(false)
                }) {
                    arrivals.push(item);
                }
            }
        }
        tx.commit()?;
        Ok(LinkedCommit {
            chats: changed.into_values().collect(),
            new_media: added,
            new_vote_polls,
            reaction_chats,
            lifecycle,
            arrivals,
        })
    }

    pub(crate) fn linked_whatsapp_chats(&self) -> Result<Vec<LinkedChat>> {
        linked_chats(&self.conn)
    }
}

fn linked_chats(conn: &Connection) -> Result<Vec<LinkedChat>> {
    let mut stmt = conn.prepare_cached(
        "SELECT r.conversation_id,c.label,r.account_scope,r.peer,r.kind
         FROM whatsapp_text_routes r JOIN conversations c ON c.id=r.conversation_id
         ORDER BY r.conversation_id DESC LIMIT ?1",
    )?;
    let mut read = stmt.query([MAX_ROUTES + 1])?;
    let mut rows = Vec::new();
    while let Some(row) = read.next()? {
        if rows.len() == MAX_ROUTES {
            return Err(Error::Invalid("linked chat limit"));
        }
        let scope = row.get(2)?;
        let group = if row.get::<_, bool>(4)? {
            Some(groups::facts(conn, &scope, &row.get(3)?)?)
        } else {
            None
        };
        rows.push(LinkedChat {
            conversation: row.get(0)?,
            label: row.get(1)?,
            scope,
            peer: row.get(3)?,
            group,
        });
    }
    Ok(rows)
}

pub type Attempt = [u8; 16];

pub struct SendTarget {
    pub peer: Scope,
    pub group: bool,
    pub label: String,
}

pub(crate) fn eligible_direct_destination(
    scope: Scope,
    chat: ConversationId,
    target: &SendTarget,
) -> bool {
    scope != [0; 32]
        && chat > 0
        && !target.group
        && target.peer != scope
        && target.peer != [0; 32]
        && (1..=256).contains(&target.label.len())
}

pub(super) fn read_reviewed_direct_destination(
    conn: &Connection,
    scope: Scope,
    chat: ConversationId,
    target: &SendTarget,
) -> Result<Vec<u8>> {
    if !eligible_direct_destination(scope, chat, target) {
        return Err(Error::MissingReference);
    }
    conn.query_row(
        "SELECT r.route FROM whatsapp_text_routes r
             JOIN conversations c ON c.id=r.conversation_id
             LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
             WHERE r.account_scope=?1 AND r.conversation_id=?2 AND r.peer=?3
               AND r.kind=0 AND c.label=?4 AND coalesce(p.archived,0)=0
               AND length(r.route) BETWEEN 29 AND 96",
        params![scope, chat, target.peer, target.label],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(Error::MissingReference)
}

impl Store {
    /// Only grant the one reviewed direct route; an explicit native
    /// attachment-style send never creates an outbox or provisional row.
    pub(crate) fn whatsapp_reviewed_direct_destination(
        &self,
        scope: Scope,
        chat: ConversationId,
        target: SendTarget,
    ) -> Result<Vec<u8>> {
        read_reviewed_direct_destination(&self.conn, scope, chat, &target)
    }
}

pub struct AuthorizeText {
    pub account: Scope,
    pub conversation: ConversationId,
    pub target: SendTarget,
    pub attempt: Attempt,
    pub created_ms: i64,
    pub body: String,
    pub quote: Option<relations::QuoteChoice>,
    pub draft: compose_drafts::Version,
}

impl AuthorizeText {
    pub(crate) fn validate(&self) -> Result<()> {
        self.draft.validate()?;
        if self.draft.route()
            != (compose_drafts::Route {
                conversation: self.conversation,
                account: self.account,
                peer: self.target.peer,
                group: self.target.group,
            })
            || self.account == [0; 32]
            || self.conversation <= 0
            || self.attempt == [0; 16]
            || self.created_ms <= 0
            || self.target.peer == [0; 32]
            || (self.target.peer == self.account
                && (self.quote.is_some()
                    || self.target.group
                    || self.target.label != self_chat::TITLE))
            || !(1..=256).contains(&self.target.label.len())
            || self
                .quote
                .is_some_and(|quote| quote.is_group() != self.target.group)
        {
            return Err(Error::Invalid("linked text send intent"));
        }
        crate::validate_message_text(&self.body)
    }
}

pub struct AuthorizedText {
    pub peer: Scope,
    pub route: Vec<u8>,
    pub group: bool,
    pub group_subject: Option<String>,
    pub attempt: Attempt,
    pub body: String,
    pub quote: Option<relations::AuthorizedQuote>,
}

#[derive(Clone, Copy)]
pub enum Submission {
    HandedToConnection,
    NotStarted,
}

fn message_marker(attempt: &Attempt, state: i64) -> String {
    // This is a private timeline projection tag, not the immutable command
    // identity (which is the unique whatsapp_text_attempts.attempt column).
    // Recognizing it needs no new table in historical readers' SQL fixtures.
    format!("/whatsapp-out/v1/{}/{state}", lower_hex(attempt))
}

impl Store {
    pub(crate) fn authorize_whatsapp_text(
        &mut self,
        send: AuthorizeText,
    ) -> Result<AuthorizedText> {
        send.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (peer, route) = tx
            .query_row(
                "SELECT r.peer,r.route FROM whatsapp_text_routes r
                 JOIN conversations c ON c.id=r.conversation_id
                 LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
                 WHERE r.conversation_id=?1 AND r.account_scope=?2
                   AND r.kind=?3 AND r.peer=?4 AND c.label=?5 AND coalesce(p.archived,0)=0",
                params![
                    send.conversation,
                    send.account,
                    send.target.group,
                    send.target.peer,
                    send.target.label
                ],
                |r| Ok((r.get::<_, Scope>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?
            .ok_or(Error::MissingReference)?;
        if !(29..=96).contains(&route.len()) || peer == [0; 32] {
            return Err(Error::MissingReference);
        }
        let seen: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_text_attempts WHERE attempt=?1)",
            [send.attempt],
            |r| r.get(0),
        )?;
        if seen {
            // Even an exact repeated request never produces another authority
            // to send. An interrupted attempt remains unknown.
            return Err(Error::Conflict);
        }
        let group_subject = if send.target.group {
            groups::facts(&tx, &send.account, &peer)?.subject
        } else {
            None
        };
        let (reply_to, quote) = if let Some(choice) = send.quote {
            let (id, quote) = relations::authorize_linked_reply(
                &tx,
                send.account,
                send.conversation,
                choice,
                send.target.group,
            )?;
            (Some(id), Some(quote))
        } else {
            (None, None)
        };
        compose_drafts::consume(&tx, self.profile, send.draft)?;
        tx.execute(
            "INSERT INTO messages(conversation_id,request_key,body,created_ms,reply_message_id) VALUES (?1,?2,?3,?4,?5)",
            params![send.conversation, message_marker(&send.attempt, 0), send.body, send.created_ms, reply_to],
        )?;
        let message = tx.last_insert_rowid();
        crate::search::index_text(&tx, message, send.conversation, &send.body)?;
        tx.execute(
            "INSERT INTO whatsapp_text_attempts(attempt,conversation_id,message_id,state) VALUES(?1,?2,?3,0)",
            params![send.attempt, send.conversation, message],
        )?;
        tx.commit()?;
        Ok(AuthorizedText {
            peer,
            route,
            group: send.target.group,
            group_subject,
            attempt: send.attempt,
            body: send.body,
            quote,
        })
    }

    pub(crate) fn settle_whatsapp_text(
        &mut self,
        account: Scope,
        chat: ConversationId,
        attempt: Attempt,
        outcome: Submission,
    ) -> Result<()> {
        let state = match outcome {
            Submission::HandedToConnection => 1,
            Submission::NotStarted => 2,
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (message, evidence, own_key, marker) = tx
            .query_row(
                "SELECT s.message_id,coalesce(b.evidence,0),
                    CASE WHEN r.kind=0 AND r.peer=r.account_scope
                         AND b.account_scope=r.account_scope AND b.peer=r.peer THEN b.message_key END,
                    m.request_key
                 FROM whatsapp_text_attempts s
                 JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
                 JOIN messages m ON m.id=s.message_id AND m.conversation_id=s.conversation_id
                 LEFT JOIN whatsapp_receipt_bindings b ON b.attempt=s.attempt
                 WHERE s.attempt=?1 AND s.conversation_id=?2 AND s.state=0 AND r.account_scope=?3",
                params![attempt, chat, account],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?,
                     r.get::<_, Option<Scope>>(2)?, r.get::<_, String>(3)?)),
            )
            .optional()?
            .ok_or(Error::MissingReference)?;
        let own_echo = own_key.is_some_and(|key| marker == self_chat::marker(&key));
        if (state == 2 && (evidence > 0 || own_echo))
            || (evidence == 0
                && !own_echo
                && tx.execute(
                    "UPDATE messages SET request_key=?3
                 WHERE id=?1 AND conversation_id=?2 AND request_key=?4",
                    params![
                        message,
                        chat,
                        message_marker(&attempt, state),
                        message_marker(&attempt, 0)
                    ],
                )? != 1)
            || tx.execute(
                "UPDATE whatsapp_text_attempts SET state=?2 WHERE attempt=?1 AND state=0",
                params![attempt, state],
            )? != 1
        {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(())
    }
}
