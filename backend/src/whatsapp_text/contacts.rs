use super::{LinkedChat, Scope, label_valid, persist_route};
use crate::{ConversationId, Error, Result, Store};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::BTreeMap;

pub const MAX_CHANGES: usize = 64;
const MAX_RECORDS: usize = 4096;
pub const MAX_BLOCKED_NAME_LOOKUPS: usize = 256;

pub(crate) fn valid_blocked_peers(scope: Scope, peers: &[Scope]) -> bool {
    scope != [0; 32]
        && peers.len() <= MAX_BLOCKED_NAME_LOOKUPS
        && peers.first().is_none_or(|peer| *peer != [0; 32])
        && peers.windows(2).all(|rows| rows[0] < rows[1])
}

pub(super) fn safe_contact_name(label: &str) -> bool {
    // Metadata-only placeholders and address-shaped labels are not names.
    !label.is_empty()
        && label_valid(label)
        && !label.starts_with("Saved contact ending ")
        && !label.contains('@')
        && label.chars().any(char::is_alphabetic)
}

pub struct SavedContact {
    pub label: String,
    pub ending: String,
    pub route: Vec<u8>,
}

pub struct ContactChange {
    pub peer: Scope,
    pub version_ms: i64,
    pub saved: Option<SavedContact>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Contact(i64),
    Chat(ConversationId),
}

/// Exact displayed row, not a phone number or a routable capability.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ContactChoice {
    scope: Scope,
    profile: [u8; 16],
    peer: Scope,
    source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GroupMemberChoice {
    pub(super) scope: Scope,
    pub(super) profile: [u8; 16],
    pub(super) peer: Scope,
    pub(super) revision: i64,
}

impl GroupMemberChoice {
    // Opaque match only; never expose an address from the local contact ledger.
    pub fn matches_directory_peer(&self, peer: Scope) -> bool {
        self.peer == peer
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BlockContactChoice(GroupMemberChoice);

pub struct BlockContactTarget {
    pub peer: Scope,
    pub label: String,
    pub ending: String,
    pub route: Vec<u8>,
}

pub struct ContactRow {
    pub choice: ContactChoice,
    pub caption: String,
    pub phone_ending: Option<String>,
    pub existing_chat: bool,
    pub group_member: Option<GroupMemberChoice>,
}

impl ContactRow {
    /// The saved-contact identity, even when its Open action uses a chat ID.
    /// Existing-chat-only rows never grant authority over account privacy.
    pub fn block_choice(&self) -> Option<BlockContactChoice> {
        self.group_member.map(BlockContactChoice)
    }
}

/// Open one already verified route supplied by the currently bound worker
/// after the user reviews its exact lookup. Never a raw addressing request.
pub struct LookedUpDirect {
    pub peer: Scope,
    pub proven_alias: Option<Scope>,
    pub route: Vec<u8>,
    pub ending: [u8; 4],
}

impl LookedUpDirect {
    pub(crate) fn valid(&self, scope: Scope) -> bool {
        scope != [0; 32]
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && self.ending.iter().all(u8::is_ascii_digit)
            && self
                .proven_alias
                .is_none_or(|peer| peer != [0; 32] && peer != self.peer)
    }
}

pub struct LinkedDirectory {
    pub rows: Vec<ContactRow>,
    pub contacts_incomplete: bool,
}

pub(crate) fn validate(scope: Scope, changes: &[ContactChange]) -> Result<()> {
    if scope == [0; 32] || !(1..=MAX_CHANGES).contains(&changes.len()) {
        return Err(Error::Invalid("linked contact batch"));
    }
    if changes.iter().any(|change| {
        change.peer == [0; 32]
            || change.version_ms <= 0
            || change.saved.as_ref().is_some_and(|saved| {
                saved.label.is_empty()
                    || !label_valid(&saved.label)
                    || saved.ending.len() != 4
                    || !saved.ending.bytes().all(|b| b.is_ascii_digit())
                    || !(29..=96).contains(&saved.route.len())
            })
    }) {
        return Err(Error::Invalid("linked contact update"));
    }
    Ok(())
}

pub(super) fn incomplete(db: &Connection, scope: Scope) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_contact_catalog_gaps WHERE account_scope=?1)",
        [scope],
        |r| r.get(0),
    )?)
}

impl Store {
    pub(crate) fn whatsapp_blocked_contact_names(
        &self,
        scope: Scope,
        peers: &[Scope],
    ) -> Result<Vec<String>> {
        if !valid_blocked_peers(scope, peers) {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        if incomplete(&tx, scope)? {
            return Err(Error::MissingReference);
        }
        let mut names = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT label FROM whatsapp_contact_directory
                 WHERE account_scope=?1 AND peer=?2 AND version_ms>0
                   AND typeof(route)='blob' AND length(route) BETWEEN 29 AND 96
                   AND typeof(label)='text' AND length(CAST(label AS BLOB)) BETWEEN 1 AND 120",
            )?;
            for peer in peers {
                let label: Option<String> = stmt
                    .query_row(params![scope, peer], |row| row.get(0))
                    .optional()?;
                if let Some(label) = label.filter(|name| safe_contact_name(name)) {
                    names.push(label);
                }
            }
        }
        tx.commit()?;
        names.sort_by_cached_key(|name| name.to_lowercase());
        Ok(names)
    }

    pub(crate) fn whatsapp_block_contact(
        &self,
        scope: Scope,
        choice: BlockContactChoice,
    ) -> Result<BlockContactTarget> {
        let BlockContactChoice(saved) = choice;
        if scope == [0; 32]
            || saved.scope != scope
            || saved.profile != self.profile
            || saved.peer == [0; 32]
            || saved.revision <= 0
        {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        if incomplete(&tx, scope)? {
            return Err(Error::MissingReference);
        }
        let (label, ending, route) = tx
            .query_row(
                "SELECT label, ending, route FROM whatsapp_contact_directory
             WHERE account_scope=?1 AND peer=?2 AND version_ms=?3 AND route IS NOT NULL",
                params![scope, saved.peer, saved.revision],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()?
            .ok_or(Error::MissingReference)?;
        if label.is_empty()
            || !label_valid(&label)
            || ending.len() != 4
            || !ending.bytes().all(|byte| byte.is_ascii_digit())
            || !(29..=96).contains(&route.len())
        {
            return Err(Error::MissingReference);
        }
        tx.commit()?;
        Ok(BlockContactTarget {
            peer: saved.peer,
            label,
            ending,
            route,
        })
    }

    pub(crate) fn update_whatsapp_contacts(
        &mut self,
        scope: Scope,
        changes: Vec<ContactChange>,
    ) -> Result<()> {
        validate(scope, &changes)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if incomplete(&tx, scope)? {
            return Ok(()); // A partial delta cannot restore missing revisions.
        }
        for change in changes {
            let saved = change.saved.as_ref();
            tx.execute(
                "INSERT INTO whatsapp_contact_directory(account_scope,peer,version_ms,label,ending,route)
                 VALUES(?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(account_scope,peer) DO UPDATE SET version_ms=excluded.version_ms,
                       label=excluded.label, ending=excluded.ending, route=excluded.route
                 WHERE excluded.version_ms>version_ms
                    OR (excluded.version_ms=version_ms AND excluded.label IS NULL AND label IS NOT NULL)",
                params![scope,change.peer,change.version_ms,saved.map(|s| &s.label),
                    saved.map(|s| &s.ending),saved.map(|s| &s.route)],
            )?;
        }
        let count = tx.query_row("SELECT count(*) FROM whatsapp_contact_directory", [], |r| {
            r.get::<_, usize>(0)
        })?;
        if count > MAX_RECORDS {
            return Err(Error::Invalid("linked contact catalogue limit"));
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn mark_whatsapp_contacts_incomplete(&mut self, scope: Scope) -> Result<()> {
        if scope == [0; 32] {
            return Err(Error::MissingReference);
        }
        self.conn.execute(
            "INSERT INTO whatsapp_contact_catalog_gaps VALUES(?1) ON CONFLICT DO NOTHING",
            [scope],
        )?;
        Ok(())
    }

    pub(crate) fn whatsapp_directory(&self, scope: Scope) -> Result<LinkedDirectory> {
        if scope == [0; 32] {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let contacts_incomplete = incomplete(&tx, scope)?;
        let mut contacts = BTreeMap::new();
        if !contacts_incomplete {
            let mut stmt = tx.prepare(
                "SELECT peer,version_ms,label,ending FROM whatsapp_contact_directory
                 WHERE account_scope=?1 AND route IS NOT NULL LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![scope, MAX_RECORDS + 1])?;
            while let Some(row) = rows.next()? {
                let peer: Scope = row.get(0)?;
                contacts.insert(
                    peer,
                    ContactRow {
                        choice: ContactChoice {
                            scope,
                            profile: self.profile,
                            peer,
                            source: Source::Contact(row.get(1)?),
                        },
                        caption: row.get(2)?,
                        phone_ending: Some(row.get(3)?),
                        existing_chat: false,
                        group_member: Some(GroupMemberChoice {
                            scope,
                            profile: self.profile,
                            peer,
                            revision: row.get(1)?,
                        }),
                    },
                );
                if contacts.len() > MAX_RECORDS {
                    return Err(Error::Invalid("linked contact catalogue limit"));
                }
            }
        }
        {
            let mut stmt = tx.prepare(
                "SELECT r.peer,c.id,c.label,coalesce(p.archived,0) FROM whatsapp_text_routes r
                 JOIN conversations c ON c.id=r.conversation_id
                 LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
                 WHERE r.account_scope=?1 AND r.kind=0 AND r.peer<>r.account_scope",
            )?;
            let mut rows = stmt.query([scope])?;
            while let Some(row) = rows.next()? {
                let peer: Scope = row.get(0)?;
                if row.get::<_, bool>(3)? {
                    contacts.remove(&peer);
                    continue;
                }
                let id = row.get::<_, ConversationId>(1)?;
                if let Some(contact) = contacts.get_mut(&peer) {
                    contact.choice.source = Source::Chat(id);
                    contact.existing_chat = true;
                } else {
                    contacts.insert(
                        peer,
                        ContactRow {
                            choice: ContactChoice {
                                scope,
                                profile: self.profile,
                                peer,
                                source: Source::Chat(id),
                            },
                            caption: row.get(2)?,
                            phone_ending: None,
                            existing_chat: true,
                            group_member: None,
                        },
                    );
                }
            }
        }
        tx.commit()?;
        let mut rows: Vec<_> = contacts.into_values().collect();
        rows.sort_by_cached_key(|row| (row.caption.to_lowercase(), row.choice.peer));
        Ok(LinkedDirectory {
            rows,
            contacts_incomplete,
        })
    }

    pub(crate) fn open_looked_up_direct(
        &mut self,
        scope: Scope,
        verified: LookedUpDirect,
    ) -> Result<LinkedChat> {
        if !verified.valid(scope) {
            return Err(Error::MissingReference);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = {
            let mut stmt = tx.prepare(
                "SELECT r.account_scope,r.peer,r.kind,c.id,c.label,coalesce(p.archived,0)
                 FROM whatsapp_text_routes r JOIN conversations c ON c.id=r.conversation_id
                 LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
                 WHERE r.peer IN (?1,?2) LIMIT 2",
            )?;
            let mut rows = stmt.query(params![verified.peer, verified.proven_alias])?;
            let found = rows
                .next()?
                .map(|r| -> rusqlite::Result<_> {
                    Ok((
                        r.get::<_, Scope>(0)?,
                        r.get::<_, Scope>(1)?,
                        r.get::<_, bool>(2)?,
                        r.get::<_, ConversationId>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, bool>(5)?,
                    ))
                })
                .transpose()?;
            if rows.next()?.is_some() {
                return Err(Error::Conflict);
            }
            found
        };
        let chat = match existing {
            Some((account, peer, false, conversation, label, false)) if account == scope => {
                // Prefer the single already-saved, positively identified
                // route without retitling, merging or unarchiving it.
                LinkedChat {
                    conversation,
                    scope,
                    peer,
                    label,
                    group: None,
                }
            }
            Some(_) => return Err(Error::Conflict),
            None => {
                let ending =
                    std::str::from_utf8(&verified.ending).map_err(|_| Error::MissingReference)?;
                persist_route(
                    &tx,
                    &scope,
                    &verified.peer,
                    &format!("Number ending in {ending}"),
                    &verified.route,
                    false,
                )?
            }
        };
        tx.commit()?;
        Ok(chat)
    }

    pub(crate) fn open_whatsapp_contact(
        &mut self,
        scope: Scope,
        choice: ContactChoice,
    ) -> Result<LinkedChat> {
        if choice.profile != self.profile || scope != choice.scope || scope == [0; 32] {
            return Err(Error::MissingReference);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx.query_row(
            "SELECT r.account_scope,c.id,c.label,coalesce(p.archived,0) FROM whatsapp_text_routes r
             JOIN conversations c ON c.id=r.conversation_id
             LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
             WHERE r.peer=?1 AND r.kind=0",
            [choice.peer], |r| Ok((r.get::<_,Scope>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?)),
        ).optional()?;
        match choice.source {
            Source::Chat(id) => {
                let (_, _, label, _) = existing
                    .filter(|(owner, chat, _, archived)| {
                        *owner == scope && *chat == id && !archived
                    })
                    .ok_or(Error::MissingReference)?;
                tx.commit()?;
                Ok(LinkedChat {
                    conversation: id,
                    scope,
                    peer: choice.peer,
                    label,
                    group: None,
                })
            }
            Source::Contact(version) => {
                if incomplete(&tx, scope)? {
                    return Err(Error::MissingReference);
                }
                let (label, capsule) = tx
                    .query_row(
                        "SELECT label,route FROM whatsapp_contact_directory
                     WHERE account_scope=?1 AND peer=?2 AND version_ms=?3 AND route IS NOT NULL",
                        params![scope, choice.peer, version],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
                    )
                    .optional()?
                    .ok_or(Error::MissingReference)?;
                if existing
                    .as_ref()
                    .is_some_and(|(account, _, _, archived)| *archived || *account != scope)
                    || !label_valid(&label)
                    || label.is_empty()
                    || !(29..=96).contains(&capsule.len())
                {
                    return Err(Error::MissingReference);
                }
                let chat = persist_route(&tx, &scope, &choice.peer, &label, &capsule, false)?;
                tx.commit()?;
                Ok(chat)
            }
        }
    }
}
