//! Re-attest the exact reviewed saved direct contacts and persist only
//! the authenticated created-group identity, never speculative members.
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::collections::BTreeSet;

use super::{
    LinkedChat, MAX_ROUTES, Scope,
    contacts::{GroupMemberChoice, incomplete},
    label_valid, persist_route,
};
use crate::{Error, Result, Store};

pub const MAX_CREATE_MEMBERS: usize = 8;

pub struct MemberSelection {
    pub choice: GroupMemberChoice,
    pub label: String,
    pub ending: String,
}

pub struct MemberRoute {
    pub peer: Scope,
    pub route: Vec<u8>,
}

pub struct CreatedGroup {
    pub peer: Scope,
    pub route: Vec<u8>,
    /// A subject actually observed in the typed response and its provider time.
    pub subject: Option<(String, i64)>,
}

impl CreatedGroup {
    pub(crate) fn valid(&self, scope: Scope) -> bool {
        scope != [0; 32]
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && self.subject.as_ref().is_none_or(|(subject, time)| {
                *time > 0 && !subject.is_empty() && label_valid(subject)
            })
    }
}

pub(crate) fn valid_members(scope: Scope, selected: &[MemberSelection]) -> bool {
    scope != [0; 32]
        && (1..=MAX_CREATE_MEMBERS).contains(&selected.len())
        && selected.iter().all(|member| {
            member.choice.scope == scope
                && member.choice.peer != [0; 32]
                && member.choice.revision > 0
                && !member.label.is_empty()
                && label_valid(&member.label)
                && member.ending.len() == 4
                && member.ending.bytes().all(|b| b.is_ascii_digit())
        })
}

impl Store {
    pub(crate) fn review_group_create(
        &self,
        scope: Scope,
        selected: Vec<MemberSelection>,
    ) -> Result<Vec<MemberRoute>> {
        if !valid_members(scope, &selected)
            || selected.iter().any(|m| m.choice.profile != self.profile)
        {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        if incomplete(&tx, scope)?
            || tx.query_row("SELECT count(*) FROM whatsapp_text_routes", [], |r| {
                r.get::<_, usize>(0)
            })? >= MAX_ROUTES
        {
            return Err(Error::Conflict);
        }
        let mut seen = BTreeSet::new();
        let mut routes = Vec::with_capacity(selected.len());
        for member in selected {
            let expected = member.choice;
            if !seen.insert(expected.peer) {
                return Err(Error::Conflict);
            }
            let route:Vec<u8>=tx.query_row(
                "SELECT route FROM whatsapp_contact_directory d
                 WHERE account_scope=?1 AND peer=?2 AND version_ms=?3 AND label=?4 AND ending=?5
                 AND length(route) BETWEEN 29 AND 96
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_text_routes r
                 JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
                 WHERE r.account_scope=d.account_scope AND r.peer=d.peer AND r.kind=0 AND p.archived=1)",
                params![scope,expected.peer,expected.revision,member.label,member.ending],
                |r|r.get(0),
            ).optional()?.ok_or(Error::Conflict)?;
            routes.push(MemberRoute {
                peer: expected.peer,
                route,
            });
        }
        tx.commit()?;
        Ok(routes)
    }

    pub(crate) fn save_created_whatsapp_group(
        &mut self,
        scope: Scope,
        group: CreatedGroup,
    ) -> Result<LinkedChat> {
        if !group.valid(scope) {
            return Err(Error::MissingReference);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((subject,time))=&group.subject
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM whatsapp_group_observations WHERE account_scope=?1 AND peer=?2)
                  OR (SELECT count(*) FROM whatsapp_group_observations)<2048",
                params![scope,group.peer],|r|r.get::<_,bool>(0))? {
            tx.execute(
                "INSERT INTO whatsapp_group_observations(account_scope,peer,subject,subject_ms)
                 VALUES(?1,?2,?3,?4) ON CONFLICT(account_scope,peer) DO UPDATE
                 SET subject=excluded.subject,subject_ms=excluded.subject_ms
                 WHERE subject_ms IS NULL OR subject_ms<excluded.subject_ms",
                params![scope,group.peer,subject,time],
            )?;
        }
        let chat = persist_route(&tx, &scope, &group.peer, "", &group.route, true)?;
        tx.commit()?;
        Ok(chat)
    }
}
