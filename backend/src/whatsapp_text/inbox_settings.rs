//! Passive app-state evidence for linked conversations. Studio preferences
//! and ordinary Inbox membership are never written by this module.
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Error, Result, Store};

use super::Scope;

pub const MAX_BATCH: usize = 64;
const PAGE_SIZE: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum Field {
    Archive = 1,
    Pin = 2,
    Mute = 3,
    Read = 4,
}

#[derive(Clone, Copy)]
pub struct Observation {
    pub peer: Scope,
    pub group: bool,
    pub field: Field,
    pub version_ms: i64,
    pub enabled: bool,
    pub mute_until_ms: Option<i64>,
}

pub(crate) fn validate(scope: Scope, rows: &[Observation]) -> Result<()> {
    if scope == [0; 32]
        || !(1..=MAX_BATCH).contains(&rows.len())
        || !rows.iter().all(|row| {
            row.peer != [0; 32]
                && row.version_ms > 0
                && row.mute_until_ms.is_none_or(|until| {
                    row.field == Field::Mute && row.enabled && (until == -1 || until > 0)
                })
        })
    {
        return Err(Error::Invalid("linked inbox observations"));
    }
    Ok(())
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(i64)]
pub enum Filter {
    #[default]
    Saved = 0,
    Archived = 1,
    Pinned = 2,
    Muted = 3,
    MarkedUnread = 4,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    account: Scope,
    profile: [u8; 16],
    filter: Filter,
    incomplete: bool,
    pin_ms: i64,
    top_msg: i64,
    chat: ConversationId,
}

pub const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
pub const EIGHT_HOURS_MS: i64 = 8 * 60 * 60 * 1_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Archive(bool),
    Pin(bool),
    MuteUntil(i64),
    MuteIndefinitely,
    Unmute,
    Read(bool),
}

impl Setting {
    pub const fn field(self) -> Field {
        match self {
            Self::Archive(_) => Field::Archive,
            Self::Pin(_) => Field::Pin,
            Self::Read(_) => Field::Read,
            Self::MuteUntil(_) | Self::MuteIndefinitely | Self::Unmute => Field::Mute,
        }
    }

    pub(crate) fn valid(self) -> bool {
        !matches!(self, Self::MuteUntil(until) if until <= 0)
    }

    fn already_observed(self, seen: Option<ObservationStamp>) -> bool {
        let Some(seen) = seen else {
            return false;
        };
        match self {
            Self::Archive(value) | Self::Pin(value) | Self::Read(value) => {
                known(Some(seen.value)) == Some(value)
            }
            Self::MuteUntil(until) => seen.value == 1 && seen.mute_until_ms == Some(until),
            Self::MuteIndefinitely => seen.value == 1 && seen.mute_until_ms == Some(-1),
            Self::Unmute => seen.value == 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ObservationStamp {
    version_ms: i64,
    value: i64,
    mute_until_ms: Option<i64>,
}

fn observation_stamp(
    version_ms: Option<i64>,
    value: Option<i64>,
    mute_until_ms: Option<i64>,
) -> Option<ObservationStamp> {
    Some(ObservationStamp {
        version_ms: version_ms?,
        value: value?,
        mute_until_ms,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SettingChoice {
    profile: [u8; 16],
    account: Scope,
    chat: ConversationId,
    peer: Scope,
    group: bool,
    field: Field,
    previous: Option<ObservationStamp>,
}

impl SettingChoice {
    // An authentic newer explicit observation about the same setting is
    // useful knowledge. It does not attribute a change to this request.
    pub fn newer_observation(self, older: Self) -> bool {
        if self.profile != older.profile
            || self.account != older.account
            || self.chat != older.chat
            || self.peer != older.peer
            || self.group != older.group
            || self.field != older.field
        {
            return false;
        }
        self.previous.is_some_and(|newer| {
            known(Some(newer.value)).is_some()
                && older
                    .previous
                    .is_none_or(|since| newer.version_ms > since.version_ms)
        })
    }
}

pub struct AuthorizedSetting {
    pub peer: Scope,
    pub group: bool,
    pub route: Vec<u8>,
    pub setting: Setting,
}

pub struct Entry {
    pub chat: ConversationId,
    pub peer: Scope,
    pub group: bool,
    pub title: String,
    pub archived: Option<bool>,
    pub pinned: Option<bool>,
    pub muted: Option<bool>,
    pub mute_until_ms: Option<i64>,
    pub read_mark: Option<bool>,
    choices: [SettingChoice; 4],
}

impl Entry {
    pub const fn choice(&self, field: Field) -> SettingChoice {
        self.choices[(field as usize) - 1]
    }
}

pub struct Page {
    pub rows: Vec<Entry>,
    pub next: Option<Cursor>,
    pub incomplete: bool,
}

fn known(value: Option<i64>) -> Option<bool> {
    match value {
        Some(1) => Some(true),
        Some(0) => Some(false),
        _ => None,
    }
}

impl Store {
    pub(crate) fn store_whatsapp_inbox_settings(
        &mut self,
        account: Scope,
        rows: Vec<Observation>,
    ) -> Result<()> {
        validate(account, &rows)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            // An early observation for a route not saved in this workspace
            // has no create/hydrate authority and is deliberately ignored.
            let mut write = tx.prepare_cached(
                "INSERT INTO whatsapp_observed_inbox_settings
                 (account_scope,peer,field,version_ms,value,mute_until_ms)
                 SELECT account_scope,peer,?4,?5,?6,?7 FROM whatsapp_text_routes
                 WHERE account_scope=?1 AND peer=?2 AND kind=?3
                   AND NOT EXISTS(SELECT 1 FROM whatsapp_inbox_observation_gap WHERE account_scope=?1)
                 ON CONFLICT(account_scope,peer,field) DO UPDATE SET
                   version_ms=excluded.version_ms,
                   value=CASE WHEN excluded.version_ms=version_ms THEN -1 ELSE excluded.value END,
                   mute_until_ms=CASE WHEN excluded.version_ms=version_ms THEN NULL
                                      ELSE excluded.mute_until_ms END
                 WHERE excluded.version_ms>version_ms OR
                    (excluded.version_ms=version_ms AND value<>-1
                     AND (value<>excluded.value OR mute_until_ms IS NOT excluded.mute_until_ms))",
            )?;
            let mut write_read = tx.prepare_cached(
                "INSERT INTO whatsapp_observed_read_marks(account_scope,peer,version_ms,value)
                 SELECT account_scope,peer,?4,?5 FROM whatsapp_text_routes
                 WHERE account_scope=?1 AND peer=?2 AND kind=?3
                   AND NOT EXISTS(SELECT 1 FROM whatsapp_inbox_observation_gap WHERE account_scope=?1)
                 ON CONFLICT(account_scope,peer) DO UPDATE SET
                   version_ms=excluded.version_ms,
                   value=CASE WHEN excluded.version_ms=version_ms THEN -1 ELSE excluded.value END
                 WHERE excluded.version_ms>version_ms OR
                   (excluded.version_ms=version_ms AND value<>-1 AND value<>excluded.value)",
            )?;
            for row in rows {
                if row.field == Field::Read {
                    write_read.execute(params![
                        account,
                        row.peer,
                        row.group,
                        row.version_ms,
                        row.enabled
                    ])?;
                    continue;
                }
                write.execute(params![
                    account,
                    row.peer,
                    row.group,
                    row.field as i64,
                    row.version_ms,
                    row.enabled,
                    row.mute_until_ms
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn mark_whatsapp_inbox_gap(&mut self, account: Scope) -> Result<()> {
        if account == [0; 32] {
            return Err(Error::Invalid("linked inbox account"));
        }
        self.conn.execute(
            "INSERT INTO whatsapp_inbox_observation_gap(account_scope) VALUES(?1) ON CONFLICT DO NOTHING",
            [account],
        )?;
        Ok(())
    }

    pub(crate) fn authorize_whatsapp_setting(
        &self,
        account: Scope,
        chat: ConversationId,
        choice: SettingChoice,
        reviewed_title: &str,
        setting: Setting,
    ) -> Result<AuthorizedSetting> {
        if !setting.valid()
            || setting.field() != choice.field
            || choice.profile != self.profile
            || choice.account != account
            || choice.chat != chat
            || choice.peer == account
            || choice.peer == [0; 32]
            || account == [0; 32]
            || chat <= 0
            || !(1..=256).contains(&reviewed_title.len())
        {
            return Err(Error::MissingReference);
        }
        let result = self
            .conn
            .query_row(
                "SELECT r.route,c.label,coalesce(a.version_ms,d.version_ms),
                    coalesce(a.value,d.value),a.mute_until_ms
             FROM whatsapp_text_routes r JOIN conversations c ON c.id=r.conversation_id
             LEFT JOIN whatsapp_observed_inbox_settings a
               ON a.account_scope=r.account_scope AND a.peer=r.peer AND a.field=?5
             LEFT JOIN whatsapp_observed_read_marks d
               ON d.account_scope=r.account_scope AND d.peer=r.peer AND ?5=4
             WHERE r.conversation_id=?1 AND r.account_scope=?2 AND r.peer=?3 AND r.kind=?4
               AND NOT EXISTS(SELECT 1 FROM whatsapp_inbox_observation_gap WHERE account_scope=?2)",
                params![
                    chat,
                    account,
                    choice.peer,
                    choice.group,
                    choice.field as i64
                ],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, String>(1)?,
                        observation_stamp(row.get(2)?, row.get(3)?, row.get(4)?),
                    ))
                },
            )
            .optional()?
            .ok_or(Error::MissingReference)?;
        let (route, title, latest) = result;
        if title != reviewed_title
            || latest != choice.previous
            || !(29..=96).contains(&route.len())
            || setting.already_observed(latest)
        {
            return Err(Error::Conflict);
        }
        Ok(AuthorizedSetting {
            peer: choice.peer,
            group: choice.group,
            route,
            setting,
        })
    }

    pub(crate) fn whatsapp_inbox_settings(
        &self,
        account: Scope,
        filter: Filter,
        before: Option<Cursor>,
        mask: bool,
    ) -> Result<Page> {
        if account == [0; 32]
            || before.is_some_and(|cursor| {
                (cursor.account, cursor.profile, cursor.filter) != (account, self.profile, filter)
            })
        {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let recorded_gap: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_inbox_observation_gap WHERE account_scope=?1)",
            [account],
            |r| r.get(0),
        )?;
        let incomplete = recorded_gap || mask;
        if before.is_some_and(|cursor| cursor.incomplete != incomplete) {
            return Err(Error::MissingReference);
        }
        if incomplete && filter != Filter::Saved {
            return Ok(Page {
                rows: Vec::new(),
                next: None,
                incomplete,
            });
        }
        let (rows, next) = {
            // Explicitly false and unknown are different. Incomplete
            // observations cannot rank, filter, or label the saved listing.
            let mut statement = tx.prepare_cached(
                "WITH visible AS (
                   SELECT c.id,r.peer,r.kind,c.label,a.value AS archived,p.value AS pinned,
                      m.value AS muted,m.mute_until_ms,a.version_ms AS archive_ms,
                      p.version_ms AS pinned_ms,m.version_ms AS mute_ms,
                      d.value AS read_mark,d.version_ms AS read_version,
                      CASE WHEN p.value=1 THEN p.version_ms ELSE 0 END AS pin_ms,
                      coalesce((SELECT z.id FROM messages z WHERE z.conversation_id=c.id
                                ORDER BY z.id DESC LIMIT 1),0) AS top_msg
                   FROM whatsapp_text_routes r JOIN conversations c ON c.id=r.conversation_id
                   LEFT JOIN whatsapp_observed_inbox_settings a
                     ON a.account_scope=r.account_scope AND a.peer=r.peer AND a.field=1 AND NOT ?2
                   LEFT JOIN whatsapp_observed_inbox_settings p
                     ON p.account_scope=r.account_scope AND p.peer=r.peer AND p.field=2 AND NOT ?2
                   LEFT JOIN whatsapp_observed_inbox_settings m
                     ON m.account_scope=r.account_scope AND m.peer=r.peer AND m.field=3 AND NOT ?2
                   LEFT JOIN whatsapp_observed_read_marks d
                     ON d.account_scope=r.account_scope AND d.peer=r.peer AND NOT ?2
                   WHERE r.account_scope=?1
                 )
                 SELECT id,peer,kind,label,archived,pinned,muted,mute_until_ms,pin_ms,top_msg,archive_ms,pinned_ms,mute_ms,read_mark,read_version
                 FROM visible
                 WHERE (?3=0 OR (?3=1 AND archived=1) OR (?3=2 AND pinned=1) OR
                        (?3=3 AND muted=1) OR (?3=4 AND read_mark=0))
                    AND (?4 IS NULL OR (pin_ms,top_msg,id)<(?4,?5,?6))
                 ORDER BY pin_ms DESC,top_msg DESC,id DESC LIMIT ?7",
            )?;
            let found = statement.query_map(
                params![
                    account,
                    incomplete,
                    filter as i64,
                    before.map(|c| c.pin_ms),
                    before.map(|c| c.top_msg),
                    before.map(|c| c.chat),
                    (PAGE_SIZE + 1) as i64
                ],
                |r| {
                    let chat = r.get(0)?;
                    let peer = r.get(1)?;
                    let group = r.get(2)?;
                    let archived = r.get(4)?;
                    let pinned = r.get(5)?;
                    let muted = r.get(6)?;
                    let mute_until_ms = r.get(7)?;
                    let read_mark = r.get(13)?;
                    let choice = |field, previous| SettingChoice {
                        profile: self.profile,
                        account,
                        chat,
                        peer,
                        group,
                        field,
                        previous,
                    };
                    Ok((
                        Entry {
                            chat,
                            peer,
                            group,
                            title: r.get(3)?,
                            archived: known(archived),
                            pinned: known(pinned),
                            muted: known(muted),
                            mute_until_ms,
                            read_mark: known(read_mark),
                            choices: [
                                choice(
                                    Field::Archive,
                                    observation_stamp(r.get(10)?, archived, None),
                                ),
                                choice(Field::Pin, observation_stamp(r.get(11)?, pinned, None)),
                                choice(
                                    Field::Mute,
                                    observation_stamp(r.get(12)?, muted, mute_until_ms),
                                ),
                                choice(Field::Read, observation_stamp(r.get(14)?, read_mark, None)),
                            ],
                        },
                        r.get::<_, i64>(8)?,
                        r.get::<_, i64>(9)?,
                    ))
                },
            )?;
            let mut rows = Vec::new();
            let mut last = None;
            let mut next = None;
            for item in found {
                let (entry, pin_ms, top_msg) = item?;
                if rows.len() == PAGE_SIZE {
                    next = last;
                    break;
                }
                if entry.chat <= 0 || entry.peer == [0; 32] {
                    return Err(Error::InboundLedger);
                }
                last = Some(Cursor {
                    account,
                    profile: self.profile,
                    filter,
                    incomplete,
                    pin_ms,
                    top_msg,
                    chat: entry.chat,
                });
                rows.push(entry);
            }
            (rows, next)
        };
        tx.commit()?;
        Ok(Page {
            rows,
            next,
            incomplete,
        })
    }
}
