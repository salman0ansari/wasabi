//! Durable polls for local group fixtures, not account or private ballots.
//! SQLite retains fixture voter slots; readers see aggregates and their own
//! selection. This is neither authentication nor anonymity.
use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{
    ConversationId, Store,
    groups::{FixtureActorId, FixtureRole},
};

const MAX_OPTIONS: usize = 8;
const MAX_QUESTION_BYTES: usize = 240;
const MAX_LABEL_BYTES: usize = 96;
const MAX_OPEN_MS: i64 = 31 * 86_400_000;
pub const MAX_FIXTURE_POLL_PAGE: usize = 48;
// Refuse accidental full-table scanning if an invalid profile claims schema
// 10 without its scoped seek index.
const POLL_PAGE_SQL: &str = "SELECT id,question,mode,cutoff_ms,observed_ms,closed_ms IS NOT NULL
 FROM fixture_group_polls INDEXED BY fixture_group_polls_conversation_desc
 WHERE conversation_id=?1 AND id<=?2 ORDER BY id DESC LIMIT ?3";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixturePollScope {
    pub conversation: ConversationId,
    pub poll: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FixtureOptionId(u8);

impl FixtureOptionId {
    pub fn new(ordinal: u8) -> Option<Self> {
        (1..=MAX_OPTIONS as u8)
            .contains(&ordinal)
            .then_some(Self(ordinal))
    }

    pub fn ordinal(self) -> u8 {
        self.0
    }
}

#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixturePollMode {
    Single = 0,
    Multiple = 1,
}

#[derive(Clone, Copy)]
pub struct NewFixturePoll<'a> {
    pub conversation: ConversationId,
    pub question: &'a str,
    pub options: &'a [&'a str],
    pub mode: FixturePollMode,
    pub now_ms: i64,
    pub cutoff_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixturePollState {
    Open,
    ClosedByAdmin,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixturePollClose {
    Closed,
    CutoffSealed,
    AlreadyClosed,
    Expired,
}

/// A local compare-and-swap token, bound to the profile, poll, voter, and
/// roster version. It is not permission to act as another voter.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FixtureBallotRevision {
    profile: [u8; 16],
    scope: FixturePollScope,
    voter: FixtureActorId,
    roster: i64,
    ballot: i64,
}

impl FixtureBallotRevision {
    pub fn scope(self) -> FixturePollScope {
        self.scope
    }
    pub fn number(self) -> i64 {
        self.ballot
    }
}

impl fmt::Debug for FixtureBallotRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixtureBallotRevision")
            .field("scope", &self.scope)
            .field("revision", &self.ballot)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureVoteOutcome {
    /// Expiry was durably sealed. No vote was written.
    CutoffSealed,
    Replaced(FixtureBallotRevision),
    Unchanged(FixtureBallotRevision),
}

#[derive(PartialEq, Eq)]
pub struct FixturePollOption {
    pub id: FixtureOptionId,
    pub label: String,
    pub votes: usize,
}

impl fmt::Debug for FixturePollOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixturePollOption")
            .field("id", &self.id)
            .field("votes", &self.votes)
            .finish_non_exhaustive()
    }
}

#[derive(PartialEq, Eq)]
pub struct FixturePollView {
    pub question: String,
    pub mode: FixturePollMode,
    pub cutoff_ms: i64,
    pub state: FixturePollState,
    /// Currently enrolled fixture slots, not an historical electorate.
    pub enrolled: usize,
    /// Distinct current participants with a selection; one count per ballot.
    pub voters: usize,
    pub options: Vec<FixturePollOption>,
    pub own_selection: Vec<FixtureOptionId>,
    pub revision: FixtureBallotRevision,
}

impl fmt::Debug for FixturePollView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixturePollView")
            .field("state", &self.state)
            .field("enrolled", &self.enrolled)
            .field("voters", &self.voters)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

/// Position in one local fixture group's descending poll list. It carries
/// scope, not permissions; every page independently checks current membership.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FixturePollCursor {
    profile: [u8; 16],
    conversation: ConversationId,
    viewer: FixtureActorId,
    last_poll: i64,
}

impl fmt::Debug for FixturePollCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixturePollCursor")
            .field("conversation", &self.conversation)
            .field("last_poll", &self.last_poll)
            .finish_non_exhaustive()
    }
}

#[derive(PartialEq, Eq)]
pub struct FixturePollSummary {
    pub scope: FixturePollScope,
    pub question: String,
    pub mode: FixturePollMode,
    pub cutoff_ms: i64,
    pub state: FixturePollState,
}

impl fmt::Debug for FixturePollSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixturePollSummary")
            .field("scope", &self.scope)
            .field("mode", &self.mode)
            .field("cutoff_ms", &self.cutoff_ms)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct FixturePollPage {
    pub rows: Vec<FixturePollSummary>,
    pub next: Option<FixturePollCursor>,
    pub viewer_role: FixtureRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixturePollError {
    NotAccessible,
    Forbidden,
    InvalidQuestion,
    InvalidOptions,
    InvalidTime,
    InvalidSelection,
    InvalidPage,
    StaleBallot,
    Closed,
    Expired,
    Storage,
}
use FixturePollError as E;

impl fmt::Display for FixturePollError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAccessible => "This local fixture poll is not accessible",
            Self::Forbidden => "The fixture actor cannot manage this poll",
            Self::InvalidQuestion => "Invalid fixture poll question",
            Self::InvalidOptions => "Invalid fixture poll options",
            Self::InvalidTime => "Invalid or earlier fixture poll time",
            Self::InvalidSelection => "Invalid fixture ballot selection",
            Self::InvalidPage => "Invalid fixture poll page size or cursor scope",
            Self::StaleBallot => "The fixture ballot or roster version is no longer current",
            Self::Closed => "The local fixture poll has been closed",
            Self::Expired => "The local fixture poll has reached its cutoff",
            Self::Storage => "The local fixture poll ledger could not be accessed",
        })
    }
}

impl std::error::Error for FixturePollError {}
impl From<rusqlite::Error> for FixturePollError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}
type Result<T> = std::result::Result<T, FixturePollError>;

struct Gate {
    role: i64,
    roster: i64,
    mode: FixturePollMode,
    observed_ms: i64,
    cutoff_ms: i64,
    closed: bool,
}

impl Gate {
    fn state(&self, now_ms: i64) -> Result<FixturePollState> {
        state_at(now_ms, self.observed_ms, self.cutoff_ms, self.closed)
    }
}

fn state_at(
    now_ms: i64,
    observed_ms: i64,
    cutoff_ms: i64,
    closed: bool,
) -> Result<FixturePollState> {
    if now_ms < observed_ms {
        return Err(E::InvalidTime);
    }
    Ok(if closed {
        FixturePollState::ClosedByAdmin
    } else if now_ms >= cutoff_ms {
        FixturePollState::Expired
    } else {
        FixturePollState::Open
    })
}

impl Store {
    /// Only a presently enrolled admin or owner can create a local poll.
    pub fn create_fixture_poll(
        &mut self,
        actor: FixtureActorId,
        cmd: NewFixturePoll<'_>,
    ) -> Result<FixturePollScope> {
        let question = clean(cmd.question, MAX_QUESTION_BYTES).ok_or(E::InvalidQuestion)?;
        if !(2..=MAX_OPTIONS).contains(&cmd.options.len()) {
            return Err(E::InvalidOptions);
        }
        let mut labels: Vec<&str> = Vec::with_capacity(cmd.options.len());
        for option in cmd.options {
            let label = clean(option, MAX_LABEL_BYTES).ok_or(E::InvalidOptions)?;
            if labels.iter().any(|old| old.eq_ignore_ascii_case(label)) {
                return Err(E::InvalidOptions);
            }
            labels.push(label);
        }
        if cmd.now_ms < 0
            || !cmd
                .cutoff_ms
                .checked_sub(cmd.now_ms)
                .is_some_and(|duration| (1..=MAX_OPEN_MS).contains(&duration))
        {
            return Err(E::InvalidTime);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        must_manage(member_role(&tx, cmd.conversation, actor)?)?;
        // Reuse the same IMMEDIATE transaction as validation, authorization
        // and option insertion. At exhaustion never fall back to SQLite's
        // random rowid choice (which would break ordered discovery).
        let highest: i64 = tx.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM fixture_group_polls",
            [],
            |r| r.get(0),
        )?;
        let poll = highest.checked_add(1).ok_or(E::Storage)?;
        ensure_one(tx.execute(
            "INSERT INTO fixture_group_polls(id,conversation_id,question,mode,created_ms,cutoff_ms,observed_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?5)",
            params![poll, cmd.conversation, question, cmd.mode as i64, cmd.now_ms, cmd.cutoff_ms],
        )?)?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO fixture_poll_options(poll_id,ordinal,label) VALUES (?1,?2,?3)",
            )?;
            for (index, label) in labels.into_iter().enumerate() {
                ensure_one(insert.execute(params![poll, index as i64 + 1, label])?)?;
            }
        }
        tx.commit()?;
        Ok(FixturePollScope {
            conversation: cmd.conversation,
            poll,
        })
    }

    /// Discover polls without opening their ballots or options. Identity and
    /// state are read in the same snapshot as the current fixture membership.
    /// Paging excludes newer inserts until an explicit first-page refresh.
    pub fn fixture_poll_page(
        &self,
        conversation: ConversationId,
        viewer: FixtureActorId,
        now_ms: i64,
        after: Option<FixturePollCursor>,
        limit: usize,
    ) -> Result<FixturePollPage> {
        if !(1..=MAX_FIXTURE_POLL_PAGE).contains(&limit) {
            return Err(E::InvalidPage);
        }
        let tx = self.conn.unchecked_transaction()?;
        let viewer_role = match member_role(&tx, conversation, viewer)? {
            0 => FixtureRole::Member,
            1 => FixtureRole::Admin,
            2 => FixtureRole::Owner,
            _ => return Err(E::Storage),
        };
        let upper = match after {
            Some(c)
                if c.profile == self.profile
                    && c.conversation == conversation
                    && c.viewer == viewer
                    && c.last_poll > 0 =>
            {
                c.last_poll - 1
            }
            Some(_) => return Err(E::InvalidPage),
            None => i64::MAX,
        };
        if now_ms < 0 {
            return Err(E::InvalidTime);
        }
        let mut rows: Vec<FixturePollSummary> = Vec::with_capacity(limit);
        let mut has_more = false;
        {
            let mut stmt = tx.prepare(POLL_PAGE_SQL)?;
            let mut query = stmt.query(params![conversation, upper, limit as i64 + 1])?;
            while let Some(row) = query.next()? {
                if rows.len() == limit {
                    has_more = true;
                    break;
                }
                let poll: i64 = row.get(0)?;
                let question: String = row.get(1)?;
                if poll <= 0 || clean(&question, MAX_QUESTION_BYTES) != Some(question.as_str()) {
                    return Err(E::Storage);
                }
                let cutoff_ms = row.get(3)?;
                rows.push(FixturePollSummary {
                    scope: FixturePollScope { conversation, poll },
                    question,
                    mode: decode_mode(row.get(2)?)?,
                    cutoff_ms,
                    state: state_at(now_ms, row.get(4)?, cutoff_ms, row.get(5)?)?,
                });
            }
        }
        let next = if has_more {
            let last_poll = rows.last().ok_or(E::Storage)?.scope.poll;
            Some(FixturePollCursor {
                profile: self.profile,
                conversation,
                viewer,
                last_poll,
            })
        } else {
            None
        };
        tx.commit()?;
        Ok(FixturePollPage {
            rows,
            next,
            viewer_role,
        })
    }

    /// A current fixture member can read the aggregate and their own ballot,
    /// including after closure. Reading does not write or seal expiry.
    pub fn fixture_poll(
        &self,
        scope: FixturePollScope,
        viewer: FixtureActorId,
        now_ms: i64,
    ) -> Result<FixturePollView> {
        let tx = self.conn.unchecked_transaction()?;
        let gate = gate(&tx, scope, viewer)?;
        let state = gate.state(now_ms)?;
        let question = tx.query_row(
            "SELECT question FROM fixture_group_polls WHERE id=?1",
            [scope.poll],
            |r| r.get(0),
        )?;
        let enrolled: u32 = tx.query_row(
            "SELECT count(*) FROM fixture_group_members WHERE conversation_id=?1",
            [scope.conversation],
            |r| r.get(0),
        )?;
        let voters: u32 = tx.query_row(
            "SELECT count(*) FROM fixture_poll_ballots WHERE poll_id=?1",
            [scope.poll],
            |r| r.get(0),
        )?;
        let (revision, own_selection) = ballot(&tx, scope.poll, viewer)?;
        let options = {
            let mut query = tx.prepare(
                "SELECT o.ordinal,o.label,(SELECT count(*) FROM fixture_poll_choices c
                 WHERE c.poll_id=o.poll_id AND c.ordinal=o.ordinal)
                 FROM fixture_poll_options o WHERE o.poll_id=?1 ORDER BY o.ordinal",
            )?;
            let mut options = Vec::new();
            let rows = query.query_map([scope.poll], |r| {
                Ok((
                    r.get::<_, u8>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                ))
            })?;
            for row in rows {
                let (id, label, votes) = row?;
                if votes > voters {
                    return Err(E::Storage);
                }
                options.push(FixturePollOption {
                    id: FixtureOptionId::new(id).ok_or(E::Storage)?,
                    label,
                    votes: votes as usize,
                });
            }
            options
        };
        if voters > enrolled || !(2..=MAX_OPTIONS).contains(&options.len()) {
            return Err(E::Storage);
        }
        tx.commit()?;
        Ok(FixturePollView {
            question,
            mode: gate.mode,
            cutoff_ms: gate.cutoff_ms,
            state,
            enrolled: enrolled as usize,
            voters: voters as usize,
            options,
            own_selection,
            revision: FixtureBallotRevision {
                profile: self.profile,
                scope,
                voter: viewer,
                roster: gate.roster,
                ballot: revision,
            },
        })
    }

    /// Atomically replace a nonempty selection. The same canonical set before
    /// cutoff is inert; a changed stale selection cannot overwrite its successor.
    pub fn cast_fixture_poll_vote(
        &mut self,
        actor: FixtureActorId,
        expected: FixtureBallotRevision,
        choices: &[FixtureOptionId],
        now_ms: i64,
    ) -> Result<FixtureVoteOutcome> {
        if expected.profile != self.profile || expected.voter != actor {
            return Err(E::StaleBallot);
        }
        if !(1..=MAX_OPTIONS).contains(&choices.len()) {
            return Err(E::InvalidSelection);
        }
        let mut choices = choices.to_vec();
        choices.sort_unstable();
        if choices.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(E::InvalidSelection);
        }
        let scope = expected.scope;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let gate = gate(&tx, scope, actor)?;
        match gate.state(now_ms)? {
            FixturePollState::ClosedByAdmin => return Err(E::Closed),
            FixturePollState::Expired => {
                let first = seal_cutoff(&tx, scope.poll, &gate)?;
                tx.commit()?;
                return if first {
                    Ok(FixtureVoteOutcome::CutoffSealed)
                } else {
                    Err(E::Expired)
                };
            }
            FixturePollState::Open => {}
        }
        let options: u8 = tx.query_row(
            "SELECT count(*) FROM fixture_poll_options WHERE poll_id=?1",
            [scope.poll],
            |r| r.get(0),
        )?;
        if (gate.mode == FixturePollMode::Single && choices.len() != 1)
            || choices.iter().any(|choice| choice.ordinal() > options)
        {
            return Err(E::InvalidSelection);
        }
        let (old, previous) = ballot(&tx, scope.poll, actor)?;
        let with_version = |ballot| FixtureBallotRevision {
            roster: gate.roster,
            ballot,
            ..expected
        };
        if previous == choices {
            return Ok(FixtureVoteOutcome::Unchanged(with_version(old)));
        }
        if expected.ballot != old || expected.roster != gate.roster {
            return Err(E::StaleBallot);
        }
        let next = old.checked_add(1).ok_or(E::Storage)?;
        if old == 0 {
            ensure_one(tx.execute("INSERT INTO fixture_poll_ballots(poll_id,conversation_id,voter,revision) VALUES (?1,?2,?3,1)",
                params![scope.poll,scope.conversation,actor.get()])?)?;
        } else {
            if tx.execute("UPDATE fixture_poll_ballots SET revision=?1 WHERE poll_id=?2 AND voter=?3 AND revision=?4",
                params![next,scope.poll,actor.get(),old])? != 1 { return Err(E::StaleBallot); }
            let deleted = tx.execute(
                "DELETE FROM fixture_poll_choices WHERE poll_id=?1 AND voter=?2",
                params![scope.poll, actor.get()],
            )?;
            if deleted != previous.len() {
                return Err(E::Storage);
            }
        }
        {
            let mut insert = tx.prepare(
                "INSERT INTO fixture_poll_choices(poll_id,voter,ordinal) VALUES (?1,?2,?3)",
            )?;
            for option in choices {
                ensure_one(insert.execute(params![scope.poll, actor.get(), option.ordinal()])?)?;
            }
        }
        if now_ms != gate.observed_ms {
            watermark(&tx, scope.poll, now_ms)?;
        }
        tx.commit()?;
        Ok(FixtureVoteOutcome::Replaced(with_version(next)))
    }

    /// Closure requires current admin/owner role, not a vote or old token.
    pub fn close_fixture_poll(
        &mut self,
        scope: FixturePollScope,
        actor: FixtureActorId,
        now_ms: i64,
    ) -> Result<FixturePollClose> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let gate = gate(&tx, scope, actor)?;
        must_manage(gate.role)?;
        match gate.state(now_ms)? {
            FixturePollState::ClosedByAdmin => Ok(FixturePollClose::AlreadyClosed),
            FixturePollState::Expired => {
                let first = seal_cutoff(&tx, scope.poll, &gate)?;
                tx.commit()?;
                Ok(if first {
                    FixturePollClose::CutoffSealed
                } else {
                    FixturePollClose::Expired
                })
            }
            FixturePollState::Open => {
                ensure_one(tx.execute("UPDATE fixture_group_polls SET closed_ms=?1,observed_ms=?1 WHERE id=?2 AND closed_ms IS NULL",
                    params![now_ms,scope.poll])?)?;
                tx.commit()?;
                Ok(FixturePollClose::Closed)
            }
        }
    }
}

fn ensure_one(rows: usize) -> Result<()> {
    if rows == 1 { Ok(()) } else { Err(E::Storage) }
}
fn clean(text: &str, limit: usize) -> Option<&str> {
    if text.len() > limit || text.chars().any(char::is_control) {
        return None;
    }
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}
fn member_role(
    conn: &Connection,
    conversation: ConversationId,
    actor: FixtureActorId,
) -> Result<i64> {
    conn.query_row(
        "SELECT role FROM fixture_group_members WHERE conversation_id=?1 AND actor=?2",
        params![conversation, actor.get()],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(E::NotAccessible)
}

fn decode_mode(mode: i64) -> Result<FixturePollMode> {
    match mode {
        0 => Ok(FixturePollMode::Single),
        1 => Ok(FixturePollMode::Multiple),
        _ => Err(E::Storage),
    }
}
fn must_manage(role: i64) -> Result<()> {
    if role == FixtureRole::Admin as i64 || role == FixtureRole::Owner as i64 {
        Ok(())
    } else {
        Err(E::Forbidden)
    }
}
fn gate(conn: &Connection, scope: FixturePollScope, actor: FixtureActorId) -> Result<Gate> {
    let (role, roster, mode, observed_ms, cutoff_ms, closed) = conn
        .query_row(
            "SELECT m.role,g.revision,p.mode,p.observed_ms,p.cutoff_ms,p.closed_ms IS NOT NULL
         FROM fixture_group_polls p
         JOIN fixture_groups g ON g.conversation_id=p.conversation_id
         JOIN fixture_group_members m ON m.conversation_id=g.conversation_id AND m.actor=?3
         WHERE p.id=?1 AND p.conversation_id=?2",
            params![scope.poll, scope.conversation, actor.get()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, i64>(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(E::NotAccessible)?;
    Ok(Gate {
        role,
        roster,
        mode: decode_mode(mode)?,
        observed_ms,
        cutoff_ms,
        closed,
    })
}

/// Only durable actions advance the explicit virtual-time watermark. An
/// authorized writer at cutoff records a seal; backdating cannot undo it.
fn seal_cutoff(conn: &Connection, poll: i64, gate: &Gate) -> Result<bool> {
    let changed = gate.observed_ms < gate.cutoff_ms;
    if changed {
        watermark(conn, poll, gate.cutoff_ms)?;
    }
    Ok(changed)
}
fn watermark(conn: &Connection, poll: i64, now: i64) -> Result<()> {
    ensure_one(conn.execute(
        "UPDATE fixture_group_polls SET observed_ms=?1 WHERE id=?2 AND observed_ms<?1",
        params![now, poll],
    )?)
}
fn ballot(
    conn: &Connection,
    poll: i64,
    actor: FixtureActorId,
) -> Result<(i64, Vec<FixtureOptionId>)> {
    let revision = conn
        .query_row(
            "SELECT revision FROM fixture_poll_ballots WHERE poll_id=?1 AND voter=?2",
            params![poll, actor.get()],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let mut stmt = conn.prepare(
        "SELECT ordinal FROM fixture_poll_choices WHERE poll_id=?1 AND voter=?2 ORDER BY ordinal",
    )?;
    let mut choices = Vec::new();
    for row in stmt.query_map(params![poll, actor.get()], |r| r.get::<_, u8>(0))? {
        choices.push(FixtureOptionId::new(row?).ok_or(E::Storage)?);
    }
    if (revision == 0) != choices.is_empty() {
        return Err(E::Storage);
    }
    Ok((revision, choices))
}

#[cfg(test)]
mod tests;
