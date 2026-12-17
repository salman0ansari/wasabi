//! Only the requested fixed privacy labels for the authenticated account cross the pipe.
use std::io::{self, Read, Write};

use super::{Scope, array, boot_ns, invalid};

const PRIVACY_VIEW_NS: u64 = 30_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ReadPrivacyKind {
    Receipts = 1,
    LastSeenOnline = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadPrivacyQuery {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
    pub(crate) kind: ReadPrivacyKind,
}

impl ReadPrivacyQuery {
    pub(super) fn valid(self) -> bool {
        self.sequence != 0 && self.scope != [0; 32]
    }
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = Self {
            sequence: u64::from_be_bytes(array(input)?),
            scope: array(input)?,
            kind: match array::<1>(input)?[0] {
                1 => ReadPrivacyKind::Receipts,
                2 => ReadPrivacyKind::LastSeenOnline,
                _ => return Err(invalid()),
            },
        };
        query.valid().then_some(query).ok_or_else(invalid)
    }
    pub(super) fn write(self, out: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.scope)?;
        out.write_all(&[self.kind as u8])
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ReadPrivacyValue {
    On = 1,
    Off = 2,
}

impl ReadPrivacyValue {
    #[allow(
        dead_code,
        reason = "only Studio chooses the explicitly reviewed opposite value"
    )]
    pub(crate) fn opposite(self) -> Self {
        match self {
            Self::On => Self::Off,
            Self::Off => Self::On,
        }
    }

    fn from_tag(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::On),
            2 => Ok(Self::Off),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ReadPrivacyObservation {
    pub(crate) value: ReadPrivacyValue,
    until_ns: u64,
}

impl ReadPrivacyObservation {
    #[allow(
        dead_code,
        reason = "only the authenticated worker creates observations"
    )]
    pub(crate) fn new(value: ReadPrivacyValue) -> Option<Self> {
        Some(Self {
            value,
            until_ns: boot_ns()?.checked_add(PRIVACY_VIEW_NS)?,
        })
    }

    pub(crate) fn remaining(self) -> Option<u64> {
        self.until_ns
            .checked_sub(boot_ns()?)
            .filter(|remaining| (1..=PRIVACY_VIEW_NS).contains(remaining))
    }
}

impl ReadPrivacyObservation {
    fn read_value(tag: u8, input: &mut impl Read) -> io::Result<Self> {
        let value = ReadPrivacyValue::from_tag(tag)?;
        let until_ns = u64::from_be_bytes(array(input)?);
        if until_ns == 0 {
            return Err(invalid());
        }
        Ok(Self { value, until_ns })
    }

    fn write(self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&[self.value as u8])?;
        out.write_all(&self.until_ns.to_be_bytes())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ReadPrivacyAccess {
    Unavailable = 0,
    Available = 1,
    Pending = 2,
}

impl ReadPrivacyAccess {
    fn read(tag: u8) -> io::Result<Self> {
        match tag {
            0 => Ok(Self::Unavailable),
            1 => Ok(Self::Available),
            2 => Ok(Self::Pending),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum LastSeenAudience {
    Everyone = 1,
    Contacts = 2,
    ContactsWithExceptions = 3,
    Nobody = 4,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum OnlineAudience {
    Everyone = 1,
    SameAsLastSeen = 2,
}

#[derive(Clone, Copy)]
pub(crate) struct VisibilityObservation {
    pub(crate) last_seen: LastSeenAudience,
    pub(crate) online: OnlineAudience,
    until_ns: u64,
}

impl VisibilityObservation {
    #[allow(
        dead_code,
        reason = "only the authenticated worker creates observations"
    )]
    pub(crate) fn new(last_seen: LastSeenAudience, online: OnlineAudience) -> Option<Self> {
        Some(Self {
            last_seen,
            online,
            until_ns: boot_ns()?.checked_add(PRIVACY_VIEW_NS)?,
        })
    }

    pub(crate) fn remaining(self) -> Option<u64> {
        self.until_ns
            .checked_sub(boot_ns()?)
            .filter(|remaining| (1..=PRIVACY_VIEW_NS).contains(remaining))
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let [last_seen, online] = array(input)?;
        let last_seen = match last_seen {
            1 => LastSeenAudience::Everyone,
            2 => LastSeenAudience::Contacts,
            3 => LastSeenAudience::ContactsWithExceptions,
            4 => LastSeenAudience::Nobody,
            _ => return Err(invalid()),
        };
        let online = match online {
            1 => OnlineAudience::Everyone,
            2 => OnlineAudience::SameAsLastSeen,
            _ => return Err(invalid()),
        };
        let until_ns = u64::from_be_bytes(array(input)?);
        if until_ns == 0 {
            return Err(invalid());
        }
        Ok(Self {
            last_seen,
            online,
            until_ns,
        })
    }

    fn write(self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&[self.last_seen as u8, self.online as u8])?;
        out.write_all(&self.until_ns.to_be_bytes())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReadPrivacyResult {
    Unavailable,
    Receipts {
        observed: ReadPrivacyObservation,
        access: ReadPrivacyAccess,
    },
    Visibility(VisibilityObservation),
}

#[derive(Clone)]
pub(crate) struct ReadPrivacyReply {
    pub(crate) query: ReadPrivacyQuery,
    pub(crate) result: ReadPrivacyResult,
}

impl ReadPrivacyReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = ReadPrivacyQuery::read(input)?;
        let result = match (query.kind, array::<1>(input)?[0]) {
            (_, 0) => ReadPrivacyResult::Unavailable,
            (ReadPrivacyKind::Receipts, 1) => ReadPrivacyResult::Receipts {
                observed: ReadPrivacyObservation::read_value(array::<1>(input)?[0], input)?,
                access: ReadPrivacyAccess::read(array::<1>(input)?[0])?,
            },
            (ReadPrivacyKind::LastSeenOnline, 2) => {
                ReadPrivacyResult::Visibility(VisibilityObservation::read(input)?)
            }
            _ => return Err(invalid()),
        };
        Ok(Self { query, result })
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.query.write(out)?;
        match (self.query.kind, self.result) {
            (_, ReadPrivacyResult::Unavailable) => out.write_all(&[0]),
            (ReadPrivacyKind::Receipts, ReadPrivacyResult::Receipts { observed, access }) => {
                out.write_all(&[1])?;
                observed.write(out)?;
                out.write_all(&[access as u8])
            }
            (ReadPrivacyKind::LastSeenOnline, ReadPrivacyResult::Visibility(observed)) => {
                out.write_all(&[2])?;
                observed.write(out)
            }
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadPrivacyChange {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
    pub(crate) reviewed_sequence: u64,
    pub(crate) value: ReadPrivacyValue,
}

impl ReadPrivacyChange {
    pub(super) fn valid(self) -> bool {
        self.sequence != 0 && self.scope != [0; 32] && self.reviewed_sequence != 0
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let command = Self {
            sequence: u64::from_be_bytes(array(input)?),
            scope: array(input)?,
            reviewed_sequence: u64::from_be_bytes(array(input)?),
            value: ReadPrivacyValue::from_tag(array::<1>(input)?[0])?,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    pub(super) fn write(self, out: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.scope)?;
        out.write_all(&self.reviewed_sequence.to_be_bytes())?;
        out.write_all(&[self.value as u8])
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReadPrivacyChangeOutcome {
    NotStarted,
    Stale,
    Unknown,
    Observed(ReadPrivacyObservation),
}

#[derive(Clone)]
pub(crate) struct ReadPrivacyChangeReply {
    pub(crate) command: ReadPrivacyChange,
    pub(crate) outcome: ReadPrivacyChangeOutcome,
}

impl ReadPrivacyChangeReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let command = ReadPrivacyChange::read(input)?;
        let outcome = match array::<1>(input)?[0] {
            0 => ReadPrivacyChangeOutcome::NotStarted,
            1 => ReadPrivacyChangeOutcome::Stale,
            2 => ReadPrivacyChangeOutcome::Unknown,
            3 => {
                let observed = ReadPrivacyObservation::read_value(array::<1>(input)?[0], input)?;
                if observed.value != command.value {
                    return Err(invalid());
                }
                ReadPrivacyChangeOutcome::Observed(observed)
            }
            _ => return Err(invalid()),
        };
        Ok(Self { command, outcome })
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.command.write(out)?;
        match self.outcome {
            ReadPrivacyChangeOutcome::NotStarted => out.write_all(&[0]),
            ReadPrivacyChangeOutcome::Stale => out.write_all(&[1]),
            ReadPrivacyChangeOutcome::Unknown => out.write_all(&[2]),
            ReadPrivacyChangeOutcome::Observed(observed)
                if observed.value == self.command.value =>
            {
                out.write_all(&[3])?;
                observed.write(out)
            }
            _ => Err(invalid()),
        }
    }
}
