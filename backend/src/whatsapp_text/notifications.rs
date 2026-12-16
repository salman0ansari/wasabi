//! Eligibility for a fresh, newly committed linked message notice. No
//! notification contents, subscriptions or preference mutations.
use rusqlite::{Connection, params};

use crate::{ConversationId, MessageId, Result};

use super::Scope;

pub(crate) const LIMIT: usize = 32;
const MAX_AGE_MS: i64 = 120_000;
const FUTURE_SKEW_MS: i64 = 30_000;

#[derive(Clone, Copy)]
pub struct Window {
    pub enabled_ms: i64,
    pub observed_ms: i64,
}

impl Window {
    pub(super) fn includes(self, at_ms: i64) -> bool {
        self.enabled_ms > 0
            && self.observed_ms >= self.enabled_ms
            && at_ms >= self.enabled_ms
            && at_ms >= self.observed_ms.saturating_sub(MAX_AGE_MS)
            && at_ms <= self.observed_ms.saturating_add(FUTURE_SKEW_MS)
    }
}

#[derive(Clone, Copy)]
pub struct Arrival {
    pub chat: ConversationId,
    pub message: MessageId,
    pub peer: Scope,
    pub group: bool,
}

pub(super) fn allowed(conn: &Connection, account: &Scope, item: Arrival, now: i64) -> Result<bool> {
    // Missing information is not a reported remote preference. Local mute
    // and archive always suppress. Suppress a positively observed WhatsApp
    // mute until a known expiry, as well as tied/known-gap evidence.
    Ok(conn.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM whatsapp_text_routes r
           LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
           LEFT JOIN whatsapp_observed_inbox_settings m
             ON m.account_scope=r.account_scope AND m.peer=r.peer AND m.field=3
           WHERE r.account_scope=?1 AND r.peer=?2 AND r.kind=?3 AND r.conversation_id=?4
             AND coalesce(p.muted,0)=0 AND coalesce(p.archived,0)=0
             AND (m.value IS NULL OR m.value=0 OR (m.value=1 AND m.mute_until_ms>0 AND m.mute_until_ms<=?5))
             AND NOT EXISTS(SELECT 1 FROM whatsapp_inbox_observation_gap WHERE account_scope=?1)
         )",
        params![account, item.peer, item.group, item.chat, now],
        |r| r.get(0),
    )?)
}
