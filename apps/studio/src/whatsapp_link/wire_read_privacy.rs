//! Only the own account's one read-receipt preference crosses the pipe.
use std::io::{self, Read, Write};

use super::{Scope, array, boot_ns, invalid};

const PRIVACY_VIEW_NS: u64 = 30_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadPrivacyQuery {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
}

impl ReadPrivacyQuery {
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
    pub(super) fn write(self, out: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.scope)
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum ReadPrivacyValue {
    On = 1,
    Off = 2,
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

pub(crate) struct ReadPrivacyReply {
    pub(crate) query: ReadPrivacyQuery,
    pub(crate) observed: Option<ReadPrivacyObservation>,
}

impl ReadPrivacyReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = ReadPrivacyQuery::read(input)?;
        let value = match array::<1>(input)?[0] {
            0 => None,
            1 => Some(ReadPrivacyValue::On),
            2 => Some(ReadPrivacyValue::Off),
            _ => return Err(invalid()),
        };
        let observed = match value {
            Some(value) => {
                let until_ns = u64::from_be_bytes(array(input)?);
                if until_ns == 0 {
                    return Err(invalid());
                }
                Some(ReadPrivacyObservation { value, until_ns })
            }
            None => None,
        };
        Ok(Self { query, observed })
    }
    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.query.write(out)?;
        match self.observed {
            None => out.write_all(&[0]),
            Some(observed) => {
                out.write_all(&[observed.value as u8])?;
                out.write_all(&observed.until_ns.to_be_bytes())
            }
        }
    }
}
