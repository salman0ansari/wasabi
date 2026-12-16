//! Read the existing, exact text attempt ledger. No dispatch, requeue,
//! receipt request, or proof by timestamp/body equality. Explicit draft
//! recovery has its own exact read and conditional write.
pub mod restore;

use rusqlite::params;

use crate::{Error, MessageId, Result, Store};

use super::{Attempt, compose_drafts::Route, message_marker};

const SCAN: usize = 384;
const PAGE: usize = 16;
const PREVIEW: i64 = 140;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    Unconfirmed,
    All,
}

#[derive(Clone, Copy)]
pub struct Cursor {
    profile: [u8; 16],
    route: Route,
    filter: Filter,
    before: MessageId,
}

pub struct Page {
    pub rows: Vec<Item>,
    pub next: Option<Cursor>,
}

#[derive(Clone, Copy)]
pub enum Status {
    HandoffUnknown,
    HandedOff,
    NotStarted,
    Sent,
    Delivered,
    Read,
    GroupAcknowledged,
    OwnDeviceObserved,
}

impl Status {
    fn unconfirmed(self) -> bool {
        matches!(self, Self::HandoffUnknown | Self::HandedOff)
    }
}

pub struct Item {
    pub saved_ms: i64,
    pub status: Status,
    pub edited: bool,
    pub revoked: bool,
    pub removed_for_me: bool,
    pub preview: Option<String>,
    pub restore: Option<restore::Candidate>,
}

pub(crate) fn validate(route: Route, filter: Filter, cursor: Option<Cursor>) -> Result<()> {
    route.validate()?;
    if cursor
        .is_some_and(|value| value.route != route || value.filter != filter || value.before <= 0)
    {
        return Err(Error::Invalid("send status cursor scope"));
    }
    Ok(())
}

// Same-chat range, capped before joins, and all projections from one read
// snapshot. A revoked or privately removed row never selects either body.
const SQL: &str = "
    WITH scan_rows AS MATERIALIZED (
        SELECT id FROM messages INDEXED BY messages_conversation_timeline
        WHERE conversation_id=?1 AND id<=?2 ORDER BY id DESC LIMIT ?3
    )
    SELECT w.id,m.created_ms,s.attempt,s.state,b.evidence,
           b.attempt IS NULL OR (b.account_scope=?4 AND b.peer=?5
                AND length(b.message_key)=32 AND b.message_key<>zeroblob(32)),
           EXISTS(SELECT 1 FROM whatsapp_own_targets t
                  WHERE t.attempt=s.attempt AND length(t.capsule) BETWEEN 29 AND 156),
           CASE WHEN length(m.request_key)<=82 THEN m.request_key END,
           CASE WHEN hidden.message_id IS NOT NULL THEN 3 ELSE life.kind END,
           CASE WHEN hidden.message_id IS NOT NULL THEN b.message_key=hidden.target AND s.state IN (0,1)
                ELSE life.kind IS NULL OR (b.message_key=life.target AND s.state IN (0,1)) END,
           CASE WHEN s.attempt IS NOT NULL AND life.kind IS NOT 2 AND hidden.message_id IS NULL
                 AND (?6=0 OR (coalesce(b.evidence,0)=0 AND s.state IN (0,1)))
                 AND length(CAST(CASE WHEN life.kind=1 THEN life.body ELSE m.body END AS BLOB)) BETWEEN 1 AND 16384
                THEN substr(CASE WHEN life.kind=1 THEN life.body ELSE m.body END,1,?7+1) END,
           ?4=?5 AND m.request_key=('/whatsapp-self/v1/' || lower(hex(b.message_key))),
           m.reply_message_id IS NULL
    FROM scan_rows w JOIN messages m ON m.id=w.id
    LEFT JOIN whatsapp_text_attempts s ON s.message_id=m.id AND s.conversation_id=m.conversation_id
         AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
         AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
    LEFT JOIN whatsapp_receipt_bindings b ON b.attempt=s.attempt
    LEFT JOIN whatsapp_message_lifecycle life ON life.message_id=m.id AND life.conversation_id=m.conversation_id
    LEFT JOIN whatsapp_removed_for_me hidden ON hidden.message_id=m.id AND hidden.conversation_id=m.conversation_id
    ORDER BY w.id DESC";

impl Store {
    pub(crate) fn whatsapp_send_review(
        &self,
        route: Route,
        filter: Filter,
        cursor: Option<Cursor>,
    ) -> Result<Page> {
        validate(route, filter, cursor)?;
        if cursor.is_some_and(|value| value.profile != self.profile) {
            return Err(Error::Invalid("send status cursor scope"));
        }
        let tx = self.conn.unchecked_transaction()?;
        let owns: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes WHERE conversation_id=?1
                AND account_scope=?2 AND peer=?3 AND kind=?4)",
            params![route.conversation, route.account, route.peer, route.group],
            |row| row.get(0),
        )?;
        if !owns {
            return Err(Error::MissingReference);
        }
        let group_recovery =
            route.group && filter == Filter::All && restore::eligible_group(&tx, route);
        let upper = cursor.map_or(i64::MAX, |value| value.before - 1);
        let mut last = None;
        let mut more = false;
        let mut rows = Vec::new();
        {
            let mut stmt = tx.prepare_cached(SQL)?;
            let mut found = stmt.query(params![
                route.conversation,
                upper,
                SCAN + 1,
                route.account,
                route.peer,
                filter == Filter::Unconfirmed,
                PREVIEW
            ])?;
            let mut scanned = 0;
            while let Some(row) = found.next()? {
                if scanned == SCAN || rows.len() == PAGE {
                    more = true;
                    break;
                }
                scanned += 1;
                let id = row.get::<_, MessageId>(0)?;
                if id <= 0 || id > upper || last.is_some_and(|older| id >= older) {
                    return Err(Error::InboundLedger);
                }
                last = Some(id);
                if let Some(attempt) = row.get::<_, Option<Attempt>>(2)?
                    && let Some(item) =
                        item(row, &attempt, self.profile, route, filter, group_recovery)?
                {
                    rows.push(item);
                }
            }
        }
        tx.commit()?;
        Ok(Page {
            rows,
            next: last.filter(|_| more).map(|before| Cursor {
                profile: self.profile,
                route,
                filter,
                before,
            }),
        })
    }
}

fn item(
    row: &rusqlite::Row<'_>,
    attempt: &Attempt,
    profile: [u8; 16],
    route: Route,
    filter: Filter,
    group_recovery: bool,
) -> Result<Option<Item>> {
    let group = route.group;
    let failed = Error::InboundLedger;
    let state = row.get::<_, i64>(3)?;
    let evidence = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
    let has_own = row.get::<_, bool>(6)?;
    let (status, expected) = match (state, evidence, group) {
        (0 | 1, 0, false) if has_own && row.get::<_, Option<bool>>(11)? == Some(true) => {
            (Status::OwnDeviceObserved, None)
        }
        (0, 0, _) => (Status::HandoffUnknown, Some(0)),
        (1, 0, _) => (Status::HandedOff, Some(1)),
        (2, 0, _) => (Status::NotStarted, Some(2)),
        (0 | 1, 1, true) if has_own => (Status::GroupAcknowledged, Some(3)),
        (0 | 1, 1, false) => (Status::Sent, Some(3)),
        (0 | 1, 2, false) => (Status::Delivered, Some(4)),
        (0 | 1, 3, false) => (Status::Read, Some(5)),
        _ => return Err(failed),
    };
    let saved_ms = row.get(1)?;
    if *attempt == [0; 16]
        || saved_ms <= 0
        || !row.get::<_, bool>(5)?
        || (if let Some(expected) = expected {
            row.get::<_, String>(7)? != message_marker(attempt, expected)
        } else {
            false
        })
    {
        return Err(failed);
    }
    let (edited, revoked, removed_for_me) = match row.get::<_, Option<i64>>(8)? {
        None => (false, false, false),
        Some(1) if has_own && row.get::<_, bool>(9)? => (true, false, false),
        Some(2) if has_own && row.get::<_, bool>(9)? => (false, true, false),
        Some(3) if !group && evidence > 0 && has_own && row.get::<_, bool>(9)? => {
            (false, false, true)
        }
        _ => return Err(failed),
    };
    if filter == Filter::Unconfirmed && !status.unconfirmed() {
        return Ok(None);
    }
    let preview = if revoked || removed_for_me {
        None
    } else {
        let text = row.get::<_, String>(10)?;
        let mut chars = text.chars();
        let mut shown: String = chars.by_ref().take(PREVIEW as usize)
            .map(|ch| if ch.is_control() || matches!(ch,
                '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            ) { ' ' } else { ch }).collect();
        if chars.next().is_some() {
            shown.push('…');
        }
        Some(shown)
    };
    let restore = if matches!(status, Status::NotStarted)
        && (!group || group_recovery)
        && route.peer != route.account
        && !edited
        && !revoked
        && !removed_for_me
        && row.get::<_, bool>(12)?
    {
        Some(restore::Candidate::new(
            profile,
            route,
            row.get(0)?,
            *attempt,
        ))
    } else {
        None
    };
    Ok(Some(Item {
        saved_ms,
        status,
        edited,
        revoked,
        removed_for_me,
        preview,
        restore,
    }))
}
