//! A private read-only snapshot of one saved ordinary linked text. The
//! companion correlates opaque actors with existing exact local contact
//! routes. Neither message bodies nor actor keys reach the view projection.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, MessageId, Result, Store};

use super::{
    Scope,
    compose_drafts::Route,
    contacts::{incomplete, safe_contact_name},
    relations::{self, Target, TargetKind},
};

const CONTACT_LIMIT: usize = 96;
const ROW_LIMIT: usize = 128;

#[derive(PartialEq, Eq)]
struct Anchor {
    identity: Scope,
    event: String,
    at_ms: i64,
    sealed_chat: Vec<u8>,
}

pub struct LocalContact {
    pub peer: Scope,
    pub sealed_route: Vec<u8>,
    revision: i64,
}

pub struct Lookup {
    profile: [u8; 16],
    route: Route,
    message: MessageId,
    anchor: Anchor,
    contacts: Vec<LocalContact>,
}

impl Lookup {
    pub fn route(&self) -> Route {
        self.route
    }

    pub fn sealed_chat(&self) -> &[u8] {
        &self.anchor.sealed_chat
    }

    pub fn contacts(&self) -> &[LocalContact] {
        &self.contacts
    }
}

pub struct ActorMatches {
    pub own: Scope,
    pub contacts: Vec<(Scope, Scope)>, // exact directory peer, chat-bound actor
}

impl ActorMatches {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.own == [0; 32]
            || self.contacts.len() > CONTACT_LIMIT
            || self
                .contacts
                .iter()
                .any(|(peer, actor)| *peer == [0; 32] || *actor == [0; 32] || *actor == self.own)
            || !self.contacts.windows(2).all(|p| p[0].0 < p[1].0)
            || self
                .contacts
                .iter()
                .map(|p| p.1)
                .collect::<BTreeSet<_>>()
                .len()
                != self.contacts.len()
        {
            return Err(Error::MissingReference);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct GlyphDetails {
    pub you: bool,
    pub contact_names: Vec<String>,
    pub other: usize,
}

#[derive(Default)]
pub struct Details {
    pub glyphs: [GlyphDetails; 7],
    pub limited: bool,
}

fn anchor(conn: &Connection, route: Route, message: MessageId) -> Result<Anchor> {
    route.validate()?;
    if message <= 0 {
        return Err(Error::MissingReference);
    }
    let stream = format!(
        "{}/{}",
        if route.group {
            "/whatsapp-group-in/v1"
        } else {
            "/whatsapp-in/v1"
        },
        super::lower_hex(&route.peer),
    );
    let (anchor, body) = conn.query_row(
        "SELECT x.own_key,e.event_key,m.created_ms,r.route,m.body
         FROM whatsapp_text_routes r
         JOIN messages m ON m.conversation_id=r.conversation_id AND m.id=?2
         JOIN whatsapp_message_references x ON x.message_id=m.id AND x.conversation_id=r.conversation_id
         JOIN inbound_events e ON e.message_id=m.id AND e.stream_key=?6
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         LEFT JOIN whatsapp_group_authors g ON g.message_id=m.id AND g.conversation_id=m.conversation_id
         WHERE r.conversation_id=?1 AND r.account_scope=?3 AND r.peer=?4 AND r.kind=?5
            AND coalesce(p.archived,0)=0 AND m.created_ms>0
            AND length(CAST(e.event_key AS BLOB))=64 AND e.event_key NOT GLOB '*[^0-9a-f]*'
            AND x.own_key<>zeroblob(32)
            AND ((r.kind=0 AND g.actor IS NULL)
                OR (r.kind=1 AND length(g.actor)=32 AND g.actor<>zeroblob(32)))
            AND length(r.route) BETWEEN 29 AND 96
            AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
            AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_text_attempts o WHERE o.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls a WHERE a.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations a WHERE a.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle a WHERE a.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me a WHERE a.message_id=m.id)",
        params![route.conversation, message, route.account, route.peer, route.group, stream],
        |row| Ok((Anchor {
            identity: row.get(0)?,
            event: row.get(1)?,
            at_ms: row.get(2)?,
            sealed_chat: row.get(3)?,
        }, row.get::<_, String>(4)?)),
    ).optional()?.ok_or(Error::MissingReference)?;
    if body == super::media::NO_CAPTION_MARKER
        || body == super::locations::MARKER
        || body == super::polls::MARKER
        || relations::resolve(
            conn,
            route.conversation,
            &route.account,
            Target {
                kind: TargetKind::Incoming,
                key: anchor.identity,
            },
        )? != Some(message)
    {
        return Err(Error::MissingReference);
    }
    crate::validate_message_text(&body)?;
    Ok(anchor)
}

fn local_contacts(
    conn: &Connection,
    route: Route,
    include_names: bool,
) -> Result<Vec<LocalContact>> {
    if !include_names || incomplete(conn, route.account)? {
        return Ok(Vec::new());
    }
    let (first, last) = if route.group {
        ([0; 32], [u8::MAX; 32])
    } else {
        (route.peer, route.peer)
    };
    let mut query = conn.prepare_cached(
        "SELECT peer,route,version_ms FROM whatsapp_contact_directory
         WHERE account_scope=?1 AND peer BETWEEN ?2 AND ?3
           AND length(route) BETWEEN 29 AND 96 AND length(CAST(label AS BLOB)) BETWEEN 1 AND 120
           AND version_ms>0 ORDER BY peer LIMIT ?4",
    )?;
    let mut found = query.query(params![route.account, first, last, CONTACT_LIMIT])?;
    let mut contacts = Vec::new();
    while let Some(row) = found.next()? {
        let peer: Scope = row.get(0)?;
        if peer != [0; 32] {
            contacts.push(LocalContact {
                peer,
                sealed_route: row.get(1)?,
                revision: row.get(2)?,
            });
        }
    }
    Ok(contacts)
}

fn matched_contacts<'a>(
    lookup: &'a Lookup,
    matches: &ActorMatches,
) -> Result<BTreeMap<Scope, &'a LocalContact>> {
    let mut known = BTreeMap::new();
    for (peer, actor) in &matches.contacts {
        let i = lookup
            .contacts
            .binary_search_by_key(peer, |c| c.peer)
            .map_err(|_| Error::MissingReference)?;
        known.insert(*actor, &lookup.contacts[i]);
    }
    Ok(known)
}

fn glyph_slot(glyph: i64, authored: i64, received: i64) -> Result<Option<usize>> {
    if !(0..=8).contains(&glyph)
        || authored <= 0
        || received <= 0
        || authored > received.saturating_add(600_000)
    {
        return Err(Error::InboundLedger);
    }
    Ok((1..=7).contains(&glyph).then(|| (glyph - 1) as usize))
}

impl Store {
    pub(crate) fn whatsapp_reaction_details_lookup(
        &self,
        route: Route,
        message: MessageId,
        include_names: bool,
    ) -> Result<Lookup> {
        let tx = self.conn.unchecked_transaction()?;
        let anchor = anchor(&tx, route, message)?;
        let contacts = local_contacts(&tx, route, include_names)?;
        tx.commit()?;
        Ok(Lookup {
            profile: self.profile,
            route,
            message,
            anchor,
            contacts,
        })
    }

    pub(crate) fn whatsapp_reaction_details(
        &self,
        lookup: Lookup,
        matches: ActorMatches,
    ) -> Result<Details> {
        matches.validate()?;
        if lookup.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let route = lookup.route;
        let message = lookup.message;
        if anchor(&tx, route, message)? != lookup.anchor {
            return Err(Error::Conflict);
        }
        let matches_by_actor = matched_contacts(&lookup, &matches)?;
        let can_name = !matches_by_actor.is_empty() && !incomplete(&tx, route.account)?;
        let mut details = Details::default();
        let own = tx
            .query_row(
                "SELECT glyph,authored_ms,server_ms FROM whatsapp_active_reactions
             WHERE conversation_id=?1 AND message_id=?2 AND actor=?3",
                params![route.conversation, message, matches.own],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((glyph, authored, received)) = own
            && let Some(slot) = glyph_slot(glyph, authored, received)?
        {
            details.glyphs[slot].you = true;
        }
        {
            let mut exact_contact = tx.prepare_cached(
                "SELECT label FROM whatsapp_contact_directory
                 WHERE account_scope=?1 AND peer=?2 AND version_ms=?3 AND route=?4
                     AND length(CAST(label AS BLOB)) BETWEEN 1 AND 120",
            )?;
            let mut query = tx.prepare_cached(
                "SELECT actor,glyph,authored_ms,server_ms FROM whatsapp_active_reactions
                 WHERE conversation_id=?1 AND message_id=?2 AND actor<>?3
                 ORDER BY actor LIMIT ?4",
            )?;
            let mut rows = query.query(params![
                route.conversation,
                message,
                matches.own,
                ROW_LIMIT + 1
            ])?;
            let mut seen = 0;
            while let Some(row) = rows.next()? {
                if seen == ROW_LIMIT {
                    details.limited = true;
                    break;
                }
                seen += 1;
                let actor: Scope = row.get(0)?;
                if actor == [0; 32] {
                    return Err(Error::InboundLedger);
                }
                if let Some(slot) = glyph_slot(row.get(1)?, row.get(2)?, row.get(3)?)? {
                    // Only read a name for a currently active, supported
                    // reaction, not every saved contact in the lookup.
                    let name: Option<String> =
                        if can_name && let Some(saved) = matches_by_actor.get(&actor) {
                            exact_contact
                                .query_row(
                                    params![
                                        route.account,
                                        saved.peer,
                                        saved.revision,
                                        &saved.sealed_route
                                    ],
                                    |row| row.get(0),
                                )
                                .optional()?
                        } else {
                            None
                        };
                    if let Some(name) = name.filter(|name| safe_contact_name(name)) {
                        details.glyphs[slot].contact_names.push(name);
                    } else {
                        details.glyphs[slot].other += 1;
                    }
                }
            }
        }
        for group in &mut details.glyphs {
            group.contact_names.sort();
        }
        tx.commit()?;
        Ok(details)
    }
}
