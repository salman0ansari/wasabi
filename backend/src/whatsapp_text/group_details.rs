//! Local route and already-known contact projection for an explicit group
//! metadata request. The roster and its fresh metadata aren't stored here.
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    Scope, SendTarget,
    contacts::{GroupMemberChoice, incomplete},
    group_create::MemberRoute,
    groups, label_valid,
};
use crate::{ConversationId, Error, Result, Store};

pub const MAX_ROSTER_ROWS: usize = 64;

pub struct Target {
    pub peer: Scope,
    pub route: Vec<u8>,
}

#[derive(Clone)]
pub struct SavedMember {
    pub choice: GroupMemberChoice,
    pub label: String,
    pub ending: String,
}

impl SavedMember {
    pub(crate) fn valid(&self, scope: Scope) -> bool {
        scope != [0; 32]
            && self.choice.scope == scope
            && self.choice.peer != [0; 32]
            && self.choice.revision > 0
            && !self.label.is_empty()
            && label_valid(&self.label)
            && self.ending.len() == 4
            && self.ending.bytes().all(|byte| byte.is_ascii_digit())
    }
}

pub type KnownRoster = Vec<Option<SavedMember>>;

pub struct MemberTarget {
    pub group: Target,
    pub member: MemberRoute,
}

fn group(conn: &Connection, scope: Scope, chat: ConversationId, peer: Scope) -> Result<Target> {
    if scope == [0; 32] || peer == [0; 32] || chat <= 0 {
        return Err(Error::MissingReference);
    }
    let route: Vec<u8> = conn
        .query_row(
            "SELECT r.route FROM whatsapp_text_routes r
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         WHERE r.account_scope=?1 AND r.conversation_id=?2 AND r.peer=?3
               AND r.kind=1 AND coalesce(p.archived,0)=0",
            params![scope, chat, peer],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    if !(29..=96).contains(&route.len()) {
        return Err(Error::MissingReference);
    }
    Ok(Target { peer, route })
}

/// Exact saved group destination. Does not authorize a provider send by itself.
pub struct ReviewedGroupDestination {
    pub route: Vec<u8>,
    pub subject: Option<String>,
}

pub(crate) fn eligible_group_destination(
    account: Scope,
    chat: ConversationId,
    target: &SendTarget,
) -> bool {
    account != [0; 32]
        && chat > 0
        && target.group
        && target.peer != [0; 32]
        && (1..=256).contains(&target.label.len())
}

pub(super) fn read_reviewed_group_destination(
    conn: &Connection,
    account: Scope,
    chat: ConversationId,
    target: &SendTarget,
) -> Result<ReviewedGroupDestination> {
    if !eligible_group_destination(account, chat, target) {
        return Err(Error::MissingReference);
    }
    conn
            .query_row(
                "SELECT r.route,g.subject FROM whatsapp_text_routes r
                 JOIN conversations c ON c.id=r.conversation_id
                 LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
                 LEFT JOIN whatsapp_group_observations g ON g.account_scope=r.account_scope AND g.peer=r.peer
                 WHERE r.account_scope=?1 AND r.conversation_id=?2 AND r.peer=?3 AND r.kind=1
                   AND c.label=?4 AND coalesce(p.archived,0)=0
                   AND coalesce(g.posting,0)=0 AND coalesce(g.expiration,0)=0
                   AND length(r.route) BETWEEN 29 AND 96
                   AND (g.subject IS NULL OR length(CAST(g.subject AS BLOB)) BETWEEN 1 AND 120)",
                params![account, chat, target.peer, target.label],
                |row| Ok(ReviewedGroupDestination { route: row.get(0)?, subject: row.get(1)? }),
            )
            .optional()?
            .filter(|proof| {
                proof.subject.as_deref().is_none_or(label_valid)
                    && target.label == groups::group_title(
                        &groups::GroupFacts { subject: proof.subject.clone(), ..Default::default() },
                        chat,
                    )
            })
            .ok_or(Error::MissingReference)
}

impl Store {
    pub(crate) fn review_group_destination(
        &self,
        account: Scope,
        chat: ConversationId,
        target: SendTarget,
    ) -> Result<ReviewedGroupDestination> {
        read_reviewed_group_destination(&self.conn, account, chat, &target)
    }

    pub(crate) fn whatsapp_group_details_target(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
    ) -> Result<Target> {
        group(&self.conn, scope, chat, peer)
    }

    pub(crate) fn whatsapp_group_details_names(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
        rows: Vec<Option<Scope>>,
    ) -> Result<KnownRoster> {
        if !(1..=MAX_ROSTER_ROWS).contains(&rows.len())
            || rows.iter().flatten().any(|key| *key == [0; 32])
        {
            return Err(Error::Invalid("linked roster names bound"));
        }
        let tx = self.conn.unchecked_transaction()?;
        group(&tx, scope, chat, peer)?;
        if incomplete(&tx, scope)? {
            return Ok(vec![None; rows.len()]);
        }
        let mut stmt = tx.prepare_cached(
            "SELECT version_ms,label,ending FROM whatsapp_contact_directory
             WHERE account_scope=?1 AND peer=?2 AND typeof(label)='text'
               AND length(CAST(label AS BLOB)) BETWEEN 1 AND 120
               AND length(ending)=4 AND length(route) BETWEEN 29 AND 96",
        )?;
        let mut names = Vec::with_capacity(rows.len());
        for key in rows {
            let known = if let Some(key) = key {
                stmt.query_row(params![scope, key], |r| {
                    Ok(SavedMember {
                        choice: GroupMemberChoice {
                            scope,
                            profile: self.profile,
                            peer: key,
                            revision: r.get(0)?,
                        },
                        label: r.get(1)?,
                        ending: r.get(2)?,
                    })
                })
                .optional()?
                .filter(|member| member.valid(scope))
            } else {
                None
            };
            names.push(known);
        }
        drop(stmt);
        tx.commit()?;
        Ok(names)
    }

    // The group route and exact saved contact must still match in one
    // snapshot before the private worker can re-check current remote authority.
    pub(crate) fn authorize_whatsapp_group_member(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
        member: SavedMember,
    ) -> Result<MemberTarget> {
        if !member.valid(scope) || member.choice.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let group = group(&tx, scope, chat, peer)?;
        if incomplete(&tx, scope)? {
            return Err(Error::Conflict);
        }
        let expected = member.choice;
        let route: Vec<u8> = tx
            .query_row(
                "SELECT route FROM whatsapp_contact_directory
             WHERE account_scope=?1 AND peer=?2 AND version_ms=?3 AND label=?4 AND ending=?5
               AND length(route) BETWEEN 29 AND 96",
                params![
                    scope,
                    expected.peer,
                    expected.revision,
                    member.label,
                    member.ending
                ],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Conflict)?;
        tx.commit()?;
        Ok(MemberTarget {
            group,
            member: MemberRoute {
                peer: expected.peer,
                route,
            },
        })
    }
}
