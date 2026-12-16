//! The named setting only, on one authenticated account's private pipe.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{Scope, array, boot_ns, bytes, invalid, write_bytes};

pub(crate) const MAX_DISPLAY_NAME: usize = 25;
const NAME_BYTES: usize = MAX_DISPLAY_NAME * 4;
const REVIEW_NS: u64 = 90_000_000_000;

pub(crate) fn valid_display_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_BYTES
        && name.chars().count() <= MAX_DISPLAY_NAME
        && name.trim() == name
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c,
                '\u{061c}'|'\u{200e}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}

fn read_name(input: &mut impl Read) -> io::Result<String> {
    let mut budget = NAME_BYTES;
    let name =
        String::from_utf8(bytes(input, 1, NAME_BYTES, &mut budget)?).map_err(|_| invalid())?;
    valid_display_name(&name)
        .then_some(name)
        .ok_or_else(invalid)
}

fn write_name(output: &mut impl Write, name: &str) -> io::Result<()> {
    if !valid_display_name(name) {
        return Err(invalid());
    }
    write_bytes(output, name.as_bytes())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DisplayNameTicket {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
}

impl DisplayNameTicket {
    fn valid(self) -> bool {
        self.sequence != 0 && self.scope != [0; 32]
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = Self {
            sequence: u64::from_be_bytes(array(input)?),
            scope: array(input)?,
        };
        ticket.valid().then_some(ticket).ok_or_else(invalid)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.scope)
    }
}

pub(crate) enum DisplayNameAction {
    Read,
    Replace { reviewed: u64, name: String },
}

pub(crate) struct DisplayNameRequest {
    pub(crate) ticket: DisplayNameTicket,
    pub(crate) action: DisplayNameAction,
}

impl DisplayNameRequest {
    pub(crate) fn valid(&self) -> bool {
        self.ticket.valid()
            && match &self.action {
                DisplayNameAction::Read => true,
                DisplayNameAction::Replace { reviewed, name } => {
                    *reviewed != 0 && *reviewed < self.ticket.sequence && valid_display_name(name)
                }
            }
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = DisplayNameTicket::read(input)?;
        let action = match array::<1>(input)?[0] {
            0 => DisplayNameAction::Read,
            1 => DisplayNameAction::Replace {
                reviewed: u64::from_be_bytes(array(input)?),
                name: read_name(input)?,
            },
            _ => return Err(invalid()),
        };
        let command = Self { ticket, action };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        self.ticket.write(output)?;
        match &self.action {
            DisplayNameAction::Read => output.write_all(&[0]),
            DisplayNameAction::Replace { reviewed, name } => {
                output.write_all(&[1])?;
                output.write_all(&reviewed.to_be_bytes())?;
                write_name(output, name)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DisplayNameAccess {
    Unavailable,
    Ready(u64),
    Pending,
}

impl DisplayNameAccess {
    #[allow(
        dead_code,
        reason = "only the authenticated worker issues display-name reviews"
    )]
    pub(crate) fn issue() -> Self {
        boot_ns()
            .and_then(|now| now.checked_add(REVIEW_NS))
            .map_or(Self::Unavailable, Self::Ready)
    }

    pub(crate) fn remaining(self) -> Option<Duration> {
        let Self::Ready(expires) = self else {
            return None;
        };
        expires
            .checked_sub(boot_ns()?)
            .filter(|left| (1..=REVIEW_NS).contains(left))
            .map(Duration::from_nanos)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            0 => Ok(Self::Unavailable),
            1 => {
                let expires = u64::from_be_bytes(array(input)?);
                (expires != 0)
                    .then_some(Self::Ready(expires))
                    .ok_or_else(invalid)
            }
            2 => Ok(Self::Pending),
            _ => Err(invalid()),
        }
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Unavailable => output.write_all(&[0]),
            Self::Ready(expires) if expires != 0 => {
                output.write_all(&[1])?;
                output.write_all(&expires.to_be_bytes())
            }
            Self::Pending => output.write_all(&[2]),
            Self::Ready(_) => Err(invalid()),
        }
    }
}

#[derive(Clone)]
pub(crate) struct DisplayNameSnapshot {
    pub(crate) name: Option<String>,
    pub(crate) access: DisplayNameAccess,
}

#[derive(Clone)]
pub(crate) enum DisplayNameOutcome {
    Reviewed(DisplayNameSnapshot),
    Observed(String),
    Stale,
    NotStarted,
    Unknown,
}

#[derive(Clone)]
pub(crate) struct DisplayNameReply {
    pub(crate) ticket: DisplayNameTicket,
    pub(crate) outcome: DisplayNameOutcome,
}

impl DisplayNameReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = DisplayNameTicket::read(input)?;
        let outcome = match array::<1>(input)?[0] {
            1 => {
                let access = DisplayNameAccess::read(input)?;
                let name = match array::<1>(input)?[0] {
                    0 => None,
                    1 => Some(read_name(input)?),
                    _ => return Err(invalid()),
                };
                DisplayNameOutcome::Reviewed(DisplayNameSnapshot { name, access })
            }
            2 => DisplayNameOutcome::Observed(read_name(input)?),
            3 => DisplayNameOutcome::Stale,
            4 => DisplayNameOutcome::NotStarted,
            5 => DisplayNameOutcome::Unknown,
            _ => return Err(invalid()),
        };
        Ok(Self { ticket, outcome })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        self.ticket.write(output)?;
        match &self.outcome {
            DisplayNameOutcome::Reviewed(review) => {
                output.write_all(&[1])?;
                review.access.write(output)?;
                if let Some(name) = review.name.as_deref() {
                    output.write_all(&[1])?;
                    write_name(output, name)
                } else {
                    output.write_all(&[0])
                }
            }
            DisplayNameOutcome::Observed(name) => {
                output.write_all(&[2])?;
                write_name(output, name)
            }
            DisplayNameOutcome::Stale => output.write_all(&[3]),
            DisplayNameOutcome::NotStarted => output.write_all(&[4]),
            DisplayNameOutcome::Unknown => output.write_all(&[5]),
        }
    }
}
