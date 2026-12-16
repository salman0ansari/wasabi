//! One reviewed direct About request and a short-lived inert text snapshot.
//! The capsule stays sealed on Studio; wire metadata contains only opaque scopes.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{MAX_ABOUT_TEXT, Scope, array, boot_ns, bytes, invalid, valid_about, write_bytes};

const SNAPSHOT_LIFE_NS: u64 = 20_000_000_000;

fn plain_about(text: &str) -> bool {
    // About is inert text. Decline readily recognizable contact identifiers
    // and links instead of extracting, rewriting or activating any of them.
    valid_about(text)
        && !text.contains('@')
        && !text.contains("://")
        && !text.to_ascii_lowercase().contains("www.")
        && text.chars().filter(|c| c.is_numeric()).take(7).count() < 7
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContactAboutTicket {
    pub(crate) sequence: u64,
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
}

impl ContactAboutTicket {
    fn valid(self) -> bool {
        self.sequence != 0
            && self.account != [0; 32]
            && self.peer != [0; 32]
            && self.account != self.peer
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = Self {
            sequence: u64::from_be_bytes(array(input)?),
            account: array(input)?,
            peer: array(input)?,
        };
        ticket.valid().then_some(ticket).ok_or_else(invalid)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.account)?;
        output.write_all(&self.peer)
    }
}

pub(crate) struct ContactAboutRequest {
    pub(crate) ticket: ContactAboutTicket,
    pub(crate) route: Vec<u8>,
}

impl ContactAboutRequest {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = ContactAboutTicket::read(input)?;
        let mut budget = 96;
        let route = bytes(input, 29, 96, &mut budget)?;
        Ok(Self { ticket, route })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !(29..=96).contains(&self.route.len()) {
            return Err(invalid());
        }
        self.ticket.write(output)?;
        write_bytes(output, &self.route)
    }
}

#[derive(Clone)]
pub(crate) struct ContactAboutSnapshot {
    text: String,
    until_ns: u64,
}

impl ContactAboutSnapshot {
    #[allow(dead_code, reason = "only the linked worker attests a new result")]
    pub(crate) fn observed(text: String) -> Option<Self> {
        if !plain_about(&text) {
            return None;
        }
        Some(Self {
            text,
            until_ns: boot_ns()?.checked_add(SNAPSHOT_LIFE_NS)?,
        })
    }

    pub(crate) fn remaining(&self) -> Option<Duration> {
        let left = self.until_ns.checked_sub(boot_ns()?)?;
        (1..=SNAPSHOT_LIFE_NS)
            .contains(&left)
            .then_some(Duration::from_nanos(left))
    }

    #[allow(dead_code, reason = "only Studio displays the bounded text")]
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    fn valid(&self) -> bool {
        self.until_ns != 0 && plain_about(&self.text)
    }
}

#[derive(Clone)]
pub(crate) struct ContactAboutReply {
    pub(crate) ticket: ContactAboutTicket,
    pub(crate) snapshot: Option<ContactAboutSnapshot>,
}

impl ContactAboutReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = ContactAboutTicket::read(input)?;
        let snapshot = match array::<1>(input)?[0] {
            0 => None,
            1 => {
                let until_ns = u64::from_be_bytes(array(input)?);
                let mut budget = MAX_ABOUT_TEXT;
                let raw = bytes(input, 1, MAX_ABOUT_TEXT, &mut budget)?;
                let value = ContactAboutSnapshot {
                    text: String::from_utf8(raw).map_err(|_| invalid())?,
                    until_ns,
                };
                if !value.valid() {
                    return Err(invalid());
                }
                Some(value)
            }
            _ => return Err(invalid()),
        };
        Ok(Self { ticket, snapshot })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if self.snapshot.as_ref().is_some_and(|value| !value.valid()) {
            return Err(invalid());
        }
        self.ticket.write(output)?;
        output.write_all(&[u8::from(self.snapshot.is_some())])?;
        if let Some(value) = &self.snapshot {
            output.write_all(&value.until_ns.to_be_bytes())?;
            write_bytes(output, value.text.as_bytes())?;
        }
        Ok(())
    }
}
