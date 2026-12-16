//! One stationary reviewed point; no raw destination, address, media,
//! tracking state or provider response data crosses this private pipe.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{Location, Scope, SendOutcome, array, boot_ns, bytes, invalid, write_bytes};

const REVIEW_NS: u64 = 90_000_000_000;

impl Location {
    #[allow(dead_code, reason = "only Studio creates the explicit location review")]
    pub(crate) fn review_deadline() -> Option<u64> {
        boot_ns()?.checked_add(REVIEW_NS)
    }
}

pub(crate) fn location_review_remaining(until: u64) -> Option<Duration> {
    until
        .checked_sub(boot_ns()?)
        .filter(|left| (1..=REVIEW_NS).contains(left))
        .map(Duration::from_nanos)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct StaticLocationTicket {
    pub(crate) sequence: u64,
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
}

impl StaticLocationTicket {
    fn valid(self) -> bool {
        self.sequence != 0 && self.account != [0; 32] && self.peer != [0; 32]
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

pub(crate) struct StaticLocationCommand {
    pub(crate) ticket: StaticLocationTicket,
    pub(crate) until_ns: u64,
    pub(crate) route: Vec<u8>,
    pub(crate) point: Location,
}

impl StaticLocationCommand {
    pub(crate) fn valid(&self) -> bool {
        self.ticket.valid()
            && self.until_ns != 0
            && (29..=96).contains(&self.route.len())
            && self.point.valid()
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = StaticLocationTicket::read(input)?;
        let until_ns = u64::from_be_bytes(array(input)?);
        let point = Location {
            latitude_e5: i32::from_be_bytes(array(input)?),
            longitude_e5: i32::from_be_bytes(array(input)?),
        };
        let mut budget = 96;
        let command = Self {
            ticket,
            until_ns,
            route: bytes(input, 29, 96, &mut budget)?,
            point,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        self.ticket.write(output)?;
        output.write_all(&self.until_ns.to_be_bytes())?;
        output.write_all(&self.point.latitude_e5.to_be_bytes())?;
        output.write_all(&self.point.longitude_e5.to_be_bytes())?;
        write_bytes(output, &self.route)
    }
}

#[derive(Clone)]
pub(crate) struct StaticLocationReply {
    pub(crate) ticket: StaticLocationTicket,
    pub(crate) outcome: SendOutcome,
}

impl StaticLocationReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(Self {
            ticket: StaticLocationTicket::read(input)?,
            outcome: SendOutcome::read(array::<1>(input)?[0])?,
        })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        self.ticket.write(output)?;
        output.write_all(&[self.outcome.tag()])
    }
}
