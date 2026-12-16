use crate::{ConversationId, Delivery, Error, Message, MessageId, Result, Store};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{GroupAuthor, LinkedChat, Scope, label_valid};

pub(crate) fn attest_author(
    tx: &Transaction<'_>,
    chat: ConversationId,
    id: MessageId,
    author: &GroupAuthor,
    applied: bool,
) -> Result<()> {
    if applied {
        tx.execute(
            "INSERT INTO whatsapp_group_authors(message_id,conversation_id,actor,display_name)
             VALUES(?1,?2,?3,?4)",
            params![id, chat, author.actor, author.label],
        )?;
        return Ok(());
    }
    let current = tx
        .query_row(
            "SELECT actor FROM whatsapp_group_authors WHERE conversation_id=?1 AND message_id=?2",
            params![chat, id],
            |r| r.get::<_, Scope>(0),
        )
        .optional()?;
    if current == Some(author.actor) {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

pub(crate) fn decorate_authors(conn: &Connection, rows: &mut [Message]) -> Result<()> {
    let group = |row: &Message| {
        matches!(
            row.delivery,
            Delivery::WhatsAppGroupReceived
                | Delivery::WhatsAppGroupMediaReceived
                | Delivery::WhatsAppGroupPollReceived
                | Delivery::WhatsAppGroupLocationReceived
        )
    };
    if !rows.iter().any(group) {
        return Ok(());
    }
    let mut find = conn.prepare_cached(
        "SELECT a.actor,a.display_name FROM whatsapp_group_authors a
         JOIN whatsapp_text_routes route ON route.conversation_id=a.conversation_id AND route.kind=1
         WHERE a.conversation_id=?1 AND a.message_id=?2",
    )?;
    for row in rows.iter_mut().filter(|r| group(r)) {
        let author = find
            .query_row(params![row.conversation, row.id], |r| {
                Ok(GroupAuthor {
                    actor: r.get(0)?,
                    label: r.get(1)?,
                    replyable: false,
                })
            })
            .optional()?
            .ok_or(Error::InboundLedger)?;
        if author.actor == [0; 32]
            || author
                .label
                .as_ref()
                .is_some_and(|s| s.is_empty() || !label_valid(s))
        {
            return Err(Error::InboundLedger);
        }
        row.group_author = Some(author);
    }
    Ok(())
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct GroupFacts {
    pub subject: Option<String>,
    /// Scope: last observed announcement setting, not the current user's role.
    pub admin_posting: Option<bool>,
    pub disappearing_secs: Option<u32>,
}

pub enum Fact {
    Subject(String),
    AdminPosting(bool),
    Disappearing(u32),
}

pub struct GroupChange {
    pub peer: Scope,
    pub at_ms: i64,
    pub fact: Fact,
}

pub(crate) fn facts(db: &Connection, scope: &Scope, peer: &Scope) -> Result<GroupFacts> {
    Ok(db.query_row(
        "SELECT subject,posting,expiration FROM whatsapp_group_observations WHERE account_scope=?1 AND peer=?2",
        params![scope,peer],|r| Ok(GroupFacts{subject:r.get(0)?,admin_posting:r.get(1)?,disappearing_secs:r.get(2)?}),
    ).optional()?.unwrap_or_default())
}

pub(super) fn group_title(facts: &GroupFacts, id: ConversationId) -> String {
    facts.subject.as_ref().map_or_else(
        || format!("WhatsApp group #{id}"),
        |s| format!("{s} · Group #{id}"),
    )
}

pub(crate) fn validate(scope: Scope, rows: &[GroupChange]) -> Result<()> {
    if scope == [0; 32]
        || !(1..=64).contains(&rows.len())
        || rows.iter().any(|r| {
            r.peer == [0; 32]
                || r.at_ms <= 0
                || match &r.fact {
                    Fact::Subject(s) => s.is_empty() || !label_valid(s),
                    Fact::AdminPosting(_) => false,
                    Fact::Disappearing(n) => *n > 31_536_000,
                }
        })
    {
        Err(Error::Invalid("linked group observations"))
    } else {
        Ok(())
    }
}

impl Store {
    pub(crate) fn update_whatsapp_groups(
        &mut self,
        scope: Scope,
        rows: Vec<GroupChange>,
    ) -> Result<Vec<LinkedChat>> {
        validate(scope, &rows)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut affected = std::collections::BTreeMap::new();
        for row in rows {
            tx.execute(
                "INSERT INTO whatsapp_group_observations(account_scope,peer) VALUES(?1,?2) ON CONFLICT DO NOTHING",
                params![scope,row.peer],
            )?;
            let changed=match row.fact {
                Fact::Subject(subject)=>tx.execute(
                    "UPDATE whatsapp_group_observations SET subject=?3,subject_ms=?4
                     WHERE account_scope=?1 AND peer=?2 AND (subject_ms IS NULL OR subject_ms<?4)",
                    params![scope,row.peer,subject,row.at_ms],
                )?,
                Fact::AdminPosting(admin)=>tx.execute(
                    "UPDATE whatsapp_group_observations SET posting=?3,posting_ms=?4
                     WHERE account_scope=?1 AND peer=?2 AND (posting_ms IS NULL OR posting_ms<?4)",
                    params![scope,row.peer,admin,row.at_ms],
                )?,
                Fact::Disappearing(expiration)=>tx.execute(
                    "UPDATE whatsapp_group_observations SET expiration=?3,expiration_ms=?4
                     WHERE account_scope=?1 AND peer=?2 AND (expiration_ms IS NULL OR expiration_ms<?4)",
                    params![scope,row.peer,expiration,row.at_ms],
                )?,
            };
            if changed == 0 {
                continue;
            }
            let chat=tx.query_row(
                "SELECT conversation_id FROM whatsapp_text_routes WHERE peer=?1 AND account_scope=?2 AND kind=1",
                params![row.peer,scope],|r|r.get::<_,i64>(0),
            ).optional()?;
            if let Some(conversation) = chat {
                let group = facts(&tx, &scope, &row.peer)?;
                let label = group_title(&group, conversation);
                tx.execute(
                    "UPDATE conversations SET label=?2 WHERE id=?1",
                    params![conversation, label],
                )?;
                affected.insert(
                    conversation,
                    LinkedChat {
                        conversation,
                        scope,
                        peer: row.peer,
                        label,
                        group: Some(group),
                    },
                );
            }
        }
        if tx.query_row(
            "SELECT count(*) FROM whatsapp_group_observations",
            [],
            |r| r.get::<_, usize>(0),
        )? > 2048
        {
            return Err(Error::Invalid("linked group observation bound"));
        }
        tx.commit()?;
        Ok(affected.into_values().collect())
    }
}
