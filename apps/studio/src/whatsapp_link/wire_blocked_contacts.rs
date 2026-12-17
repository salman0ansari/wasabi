//! Scoped, transient blocklist observation. Only opaque peer matches cross;
//! no JIDs, phone fragments, remote names, timestamps or mutation authority.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{Scope, array, boot_ns, invalid};

pub(crate) const MAX_BLOCKED_CONTACTS: usize = 256;
const BLOCKLIST_LIFE_NS: u64 = 60_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockedContactsQuery {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
}

impl BlockedContactsQuery {
    pub(super) fn valid(self) -> bool {
        self.sequence != 0 && self.scope != [0; 32]
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = Self {
            sequence: u64::from_be_bytes(array(input)?),
            scope: array(input)?,
        };
        query.valid().then_some(query).ok_or_else(invalid)
    }

    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.scope)
    }
}

pub(crate) fn blocked_contacts_remaining(until_ns: u64) -> Option<Duration> {
    let left = until_ns.checked_sub(boot_ns()?)?;
    (1..=BLOCKLIST_LIFE_NS)
        .contains(&left)
        .then_some(Duration::from_nanos(left))
}

#[derive(Clone)]
pub(crate) struct BlockedContactsView {
    pub(crate) peers: Vec<Scope>,
    pub(crate) unnamed: bool,
    pub(crate) until_ns: u64,
}

impl BlockedContactsView {
    #[allow(dead_code, reason = "only the companion attests a fresh blocklist")]
    pub(crate) fn observed(peers: Vec<Scope>, unnamed: bool, received_ns: u64) -> Option<Self> {
        let view = Self {
            peers,
            unnamed,
            until_ns: received_ns.checked_add(BLOCKLIST_LIFE_NS)?,
        };
        (view.valid() && blocked_contacts_remaining(view.until_ns).is_some()).then_some(view)
    }

    fn valid(&self) -> bool {
        self.until_ns != 0
            && self.peers.len() <= MAX_BLOCKED_CONTACTS
            && self.peers.first().is_none_or(|peer| *peer != [0; 32])
            && self.peers.windows(2).all(|rows| rows[0] < rows[1])
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let until_ns = u64::from_be_bytes(array(input)?);
        let unnamed = match array::<1>(input)?[0] {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        };
        let count = usize::from(u16::from_be_bytes(array(input)?));
        if count > MAX_BLOCKED_CONTACTS {
            return Err(invalid());
        }
        let mut peers = Vec::with_capacity(count);
        for _ in 0..count {
            peers.push(array(input)?);
        }
        let view = Self {
            peers,
            unnamed,
            until_ns,
        };
        view.valid().then_some(view).ok_or_else(invalid)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.until_ns.to_be_bytes())?;
        output.write_all(&[u8::from(self.unnamed)])?;
        output.write_all(&(self.peers.len() as u16).to_be_bytes())?;
        for peer in &self.peers {
            output.write_all(peer)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) enum BlockedContactsOutcome {
    Unavailable,
    TooLarge,
    Observed(BlockedContactsView),
}

#[derive(Clone)]
pub(crate) struct BlockedContactsReply {
    pub(crate) query: BlockedContactsQuery,
    pub(crate) outcome: BlockedContactsOutcome,
}

impl BlockedContactsReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = BlockedContactsQuery::read(input)?;
        let outcome = match array::<1>(input)?[0] {
            1 => BlockedContactsOutcome::Unavailable,
            2 => BlockedContactsOutcome::TooLarge,
            3 => BlockedContactsOutcome::Observed(BlockedContactsView::read(input)?),
            _ => return Err(invalid()),
        };
        Ok(Self { query, outcome })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        self.query.write(output)?;
        match &self.outcome {
            BlockedContactsOutcome::Unavailable => output.write_all(&[1]),
            BlockedContactsOutcome::TooLarge => output.write_all(&[2]),
            BlockedContactsOutcome::Observed(view) => {
                output.write_all(&[3])?;
                view.write(output)
            }
        }
    }
}
