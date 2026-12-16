//! Fixed-size summaries. No provider call ID, address, payload, or call control.
use std::io::{self, Read, Write};

use super::{Scope, array, invalid};

pub(crate) const CALL_MAILBOX: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum CallOutcome {
    Connected = 1,
    Missed = 2,
    Rejected = 3,
    Cancelled = 4,
    AnsweredElsewhere = 5,
    Failed = 6,
}

impl CallOutcome {
    fn read(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::Connected),
            2 => Ok(Self::Missed),
            3 => Ok(Self::Rejected),
            4 => Ok(Self::Cancelled),
            5 => Ok(Self::AnsweredElsewhere),
            6 => Ok(Self::Failed),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct CallObservation {
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) started_ms: i64,
    pub(crate) placed: bool,
    pub(crate) outcome: CallOutcome,
}

impl CallObservation {
    fn valid(self) -> bool {
        self.account != [0; 32]
            && self.peer != [0; 32]
            && self.peer != self.account
            && self.key != [0; 32]
            && self.started_ms > 0
            && !(self.placed
                && matches!(
                    self.outcome,
                    CallOutcome::Missed | CallOutcome::AnsweredElsewhere
                ))
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let account = array(input)?;
        let peer = array(input)?;
        let key = array(input)?;
        let started_ms = i64::from_be_bytes(array(input)?);
        let [placed, outcome] = array(input)?;
        let entry = Self {
            account,
            peer,
            key,
            started_ms,
            placed: match placed {
                0 => false,
                1 => true,
                _ => return Err(invalid()),
            },
            outcome: CallOutcome::read(outcome)?,
        };
        if entry.valid() {
            Ok(entry)
        } else {
            Err(invalid())
        }
    }

    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.account)?;
        output.write_all(&self.peer)?;
        output.write_all(&self.key)?;
        output.write_all(&self.started_ms.to_be_bytes())?;
        output.write_all(&[u8::from(self.placed), self.outcome as u8])
    }
}
