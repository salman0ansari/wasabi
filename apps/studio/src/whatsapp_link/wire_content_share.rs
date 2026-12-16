//! Manually reviewed fixed data for one exact destination. A group may
//! receive only a static point. No names, coordinates, phone numbers or
//! message IDs come back in the result.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{
    Location, MAX_TEXT, Scope, SendOutcome, array, boot_ns, bytes, invalid, phone_digits,
    valid_card_name, valid_group_subject, valid_text, write_bytes,
};

const REVIEW_NS: u64 = 90_000_000_000;

pub(crate) fn content_share_remaining(until: u64) -> Option<Duration> {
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
pub(crate) struct ContentShareTicket {
    pub(crate) sequence: u64,
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
    pub(crate) group: bool,
}

impl ContentShareTicket {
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
            group: match array::<1>(input)?[0] {
                0 => false,
                1 => true,
                _ => return Err(invalid()),
            },
        };
        ticket.valid().then_some(ticket).ok_or_else(invalid)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.account)?;
        output.write_all(&self.peer)?;
        output.write_all(&[u8::from(self.group)])
    }
}

pub(crate) struct OwnForward {
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) key: Scope,
    pub(crate) capsule: Vec<u8>,
    pub(crate) body: String,
}

impl OwnForward {
    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && self.key != [0; 32]
            && (29..=96).contains(&self.route.len())
            && (29..=156).contains(&self.capsule.len())
            && valid_text(&self.body)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let peer = array(input)?;
        let key = array(input)?;
        let mut budget = 96 + 156 + MAX_TEXT;
        let route = bytes(input, 29, 96, &mut budget)?;
        let capsule = bytes(input, 29, 156, &mut budget)?;
        let body =
            String::from_utf8(bytes(input, 1, MAX_TEXT, &mut budget)?).map_err(|_| invalid())?;
        let value = Self {
            peer,
            route,
            key,
            capsule,
            body,
        };
        value.valid().then_some(value).ok_or_else(invalid)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.peer)?;
        output.write_all(&self.key)?;
        write_bytes(output, &self.route)?;
        write_bytes(output, &self.capsule)?;
        write_bytes(output, self.body.as_bytes())
    }
}

pub(crate) enum ContentShareBody {
    Location(Location),
    Contact(OutgoingContact),
    Forward(Box<OwnForward>),
}

impl ContentShareBody {
    #[allow(dead_code, reason = "only Studio starts a content share review")]
    pub(crate) fn review_deadline() -> Option<u64> {
        boot_ns()?.checked_add(REVIEW_NS)
    }

    fn valid(&self) -> bool {
        match self {
            Self::Location(point) => point.valid(),
            Self::Contact(contact) => contact.valid(),
            Self::Forward(forward) => forward.valid(),
        }
    }
}

pub(crate) struct ContentShareCommand {
    pub(crate) ticket: ContentShareTicket,
    pub(crate) until_ns: u64,
    pub(crate) route: Vec<u8>,
    pub(crate) body: ContentShareBody,
    pub(crate) group_subject: Option<String>,
}

impl ContentShareCommand {
    pub(crate) fn valid(&self) -> bool {
        self.ticket.valid()
            && self.until_ns != 0
            && (29..=96).contains(&self.route.len())
            && self.body.valid()
            && if self.ticket.group {
                matches!(&self.body, ContentShareBody::Location(_))
                    && self
                        .group_subject
                        .as_deref()
                        .is_some_and(valid_group_subject)
            } else {
                self.group_subject.is_none()
                    && match &self.body {
                        ContentShareBody::Forward(forward) => {
                            forward.peer != self.ticket.account && forward.peer != self.ticket.peer
                        }
                        _ => true,
                    }
            }
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = ContentShareTicket::read(input)?;
        let until_ns = u64::from_be_bytes(array(input)?);
        let mut budget = 96
            + if ticket.group {
                120
            } else {
                OutgoingContact::NAME_BYTES + OutgoingContact::PHONE_BYTES
            };
        let route = bytes(input, 29, 96, &mut budget)?;
        let group_subject = if ticket.group {
            Some(String::from_utf8(bytes(input, 1, 120, &mut budget)?).map_err(|_| invalid())?)
        } else {
            None
        };
        let body = match array::<1>(input)?[0] {
            0 => ContentShareBody::Location(Location {
                latitude_e5: i32::from_be_bytes(array(input)?),
                longitude_e5: i32::from_be_bytes(array(input)?),
            }),
            1 if !ticket.group => {
                let name =
                    String::from_utf8(bytes(input, 1, OutgoingContact::NAME_BYTES, &mut budget)?)
                        .map_err(|_| invalid())?;
                let phone =
                    String::from_utf8(bytes(input, 8, OutgoingContact::PHONE_BYTES, &mut budget)?)
                        .map_err(|_| invalid())?;
                ContentShareBody::Contact(OutgoingContact { name, phone })
            }
            2 if !ticket.group => ContentShareBody::Forward(Box::new(OwnForward::read(input)?)),
            _ => return Err(invalid()),
        };
        let command = Self {
            ticket,
            until_ns,
            route,
            body,
            group_subject,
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
        if let Some(subject) = &self.group_subject {
            write_bytes(output, subject.as_bytes())?;
        }
        match &self.body {
            ContentShareBody::Location(point) => {
                output.write_all(&[0])?;
                output.write_all(&point.latitude_e5.to_be_bytes())?;
                output.write_all(&point.longitude_e5.to_be_bytes())
            }
            ContentShareBody::Contact(card) => {
                output.write_all(&[1])?;
                write_bytes(output, card.name.as_bytes())?;
                write_bytes(output, card.phone.as_bytes())
            }
            ContentShareBody::Forward(forward) => {
                output.write_all(&[2])?;
                forward.write(output)
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct ContentShareReply {
    pub(crate) ticket: ContentShareTicket,
    pub(crate) outcome: SendOutcome,
}

impl ContentShareReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(Self {
            ticket: ContentShareTicket::read(input)?,
            outcome: SendOutcome::read(array::<1>(input)?[0])?,
        })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        self.ticket.write(output)?;
        output.write_all(&[self.outcome.tag()])
    }
}
