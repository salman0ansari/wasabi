//! One manually reviewed direct-only share. Bounded contact fields are
//! transient; replies never contain a name, number, remote ID or message.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{
    Location, Scope, SendOutcome, array, boot_ns, bytes, invalid, phone_digits, valid_card_name,
    write_bytes,
};

const REVIEW_NS: u64 = 90_000_000_000;

pub(crate) fn direct_share_remaining(until: u64) -> Option<Duration> {
    until
        .checked_sub(boot_ns()?)
        .filter(|left| (1..=REVIEW_NS).contains(left))
        .map(Duration::from_nanos)
}

pub(crate) struct OutgoingContact {
    pub(crate) name: String,
    pub(crate) phone: String,
}

impl OutgoingContact {
    // FN and the 5-part N each fit on one vCard line without a fold.
    pub(crate) const NAME_BYTES: usize = 60;
    pub(crate) const PHONE_BYTES: usize = 16;

    pub(crate) fn valid_fields(name: &str, phone: &str) -> bool {
        name.len() <= Self::NAME_BYTES
            && valid_card_name(name)
            && name.chars().any(char::is_alphabetic)
            && name.split(' ').all(|word| {
                let token = word.strip_suffix('.').unwrap_or(word);
                !token.is_empty()
                    && token.chars().all(|c| {
                        c.is_alphabetic() || c.is_ascii_digit() || matches!(c, '-' | '\'' | '’')
                    })
            })
            && phone_digits(phone).is_some()
    }

    fn valid(&self) -> bool {
        Self::valid_fields(&self.name, &self.phone)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectShareTicket {
    pub(crate) sequence: u64,
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
}

impl DirectShareTicket {
    fn valid(self) -> bool {
        self.sequence != 0
            && self.account != [0; 32]
            && self.peer != [0; 32]
            && self.peer != self.account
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

pub(crate) enum DirectShareBody {
    Location(Location),
    Contact(OutgoingContact),
}

impl DirectShareBody {
    #[allow(dead_code, reason = "only Studio starts a direct share review")]
    pub(crate) fn review_deadline() -> Option<u64> {
        boot_ns()?.checked_add(REVIEW_NS)
    }

    fn valid(&self) -> bool {
        match self {
            Self::Location(point) => point.valid(),
            Self::Contact(contact) => contact.valid(),
        }
    }
}

pub(crate) struct DirectShareCommand {
    pub(crate) ticket: DirectShareTicket,
    pub(crate) until_ns: u64,
    pub(crate) route: Vec<u8>,
    pub(crate) body: DirectShareBody,
}

impl DirectShareCommand {
    pub(crate) fn valid(&self) -> bool {
        self.ticket.valid()
            && self.until_ns != 0
            && (29..=96).contains(&self.route.len())
            && self.body.valid()
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = DirectShareTicket::read(input)?;
        let until_ns = u64::from_be_bytes(array(input)?);
        let mut budget = 96 + OutgoingContact::NAME_BYTES + OutgoingContact::PHONE_BYTES;
        let route = bytes(input, 29, 96, &mut budget)?;
        let body = match array::<1>(input)?[0] {
            0 => DirectShareBody::Location(Location {
                latitude_e5: i32::from_be_bytes(array(input)?),
                longitude_e5: i32::from_be_bytes(array(input)?),
            }),
            1 => {
                let name =
                    String::from_utf8(bytes(input, 1, OutgoingContact::NAME_BYTES, &mut budget)?)
                        .map_err(|_| invalid())?;
                let phone =
                    String::from_utf8(bytes(input, 8, OutgoingContact::PHONE_BYTES, &mut budget)?)
                        .map_err(|_| invalid())?;
                DirectShareBody::Contact(OutgoingContact { name, phone })
            }
            _ => return Err(invalid()),
        };
        let command = Self {
            ticket,
            until_ns,
            route,
            body,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        self.ticket.write(output)?;
        output.write_all(&self.until_ns.to_be_bytes())?;
        write_bytes(output, &self.route)?;
        match &self.body {
            DirectShareBody::Location(point) => {
                output.write_all(&[0])?;
                output.write_all(&point.latitude_e5.to_be_bytes())?;
                output.write_all(&point.longitude_e5.to_be_bytes())
            }
            DirectShareBody::Contact(card) => {
                output.write_all(&[1])?;
                write_bytes(output, card.name.as_bytes())?;
                write_bytes(output, card.phone.as_bytes())
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct DirectShareReply {
    pub(crate) ticket: DirectShareTicket,
    pub(crate) outcome: SendOutcome,
}

impl DirectShareReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(Self {
            ticket: DirectShareTicket::read(input)?,
            outcome: SendOutcome::read(array::<1>(input)?[0])?,
        })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        self.ticket.write(output)?;
        output.write_all(&[self.outcome.tag()])
    }
}
