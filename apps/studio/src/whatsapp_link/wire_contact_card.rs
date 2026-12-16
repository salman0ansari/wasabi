//! The contact-card index is bodyless. Only an exact, live review request
//! returns plain presentation fields; raw vCard/provider IDs never cross.
use std::io::{self, Read, Write};

use super::{Scope, array, boot_ns, bytes, invalid, write_bytes};

pub(crate) const CONTACT_CARD_CAPACITY: usize = 16;
pub(crate) const CONTACT_CARD_LIFE_NS: u64 = 300_000_000_000;
const CARD_NAME: usize = 120;

pub(crate) fn valid_card_name(value: &str) -> bool {
    (1..=CARD_NAME).contains(&value.len())
        && value.trim() == value
        && !value.to_ascii_lowercase().contains("www.")
        && !value.chars().any(|c| {
            c.is_control()
                || matches!(c,
            ':' | '<' | '>' | '/' | '\\' | '@' | ';' | '\u{061c}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

fn valid_phone(value: &str) -> bool {
    value.strip_prefix('+').is_some_and(|digits| {
        (7..=15).contains(&digits.len())
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContactCardNotice {
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) received_ms: i64,
    pub(crate) until_ns: u64,
}

impl ContactCardNotice {
    fn valid(self) -> bool {
        self.account != [0; 32]
            && self.peer != [0; 32]
            && self.key != [0; 32]
            && self.received_ms > 0
            && self.until_ns != 0
    }

    pub(crate) fn live(self) -> bool {
        self.valid()
            && boot_ns().is_some_and(|now| {
                self.until_ns > now && self.until_ns - now <= CONTACT_CARD_LIFE_NS
            })
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let notice = Self {
            account: array(input)?,
            peer: array(input)?,
            key: array(input)?,
            received_ms: i64::from_be_bytes(array(input)?),
            until_ns: u64::from_be_bytes(array(input)?),
        };
        notice.valid().then_some(notice).ok_or_else(invalid)
    }
    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.account)?;
        output.write_all(&self.peer)?;
        output.write_all(&self.key)?;
        output.write_all(&self.received_ms.to_be_bytes())?;
        output.write_all(&self.until_ns.to_be_bytes())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContactCardQuery {
    pub(crate) sequence: u64,
    pub(crate) notice: ContactCardNotice,
}

impl ContactCardQuery {
    pub(super) fn valid(self) -> bool {
        self.sequence != 0 && self.notice.valid()
    }
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = Self {
            sequence: u64::from_be_bytes(array(input)?),
            notice: ContactCardNotice::read(input)?,
        };
        query.valid().then_some(query).ok_or_else(invalid)
    }
    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        self.notice.write(output)
    }
}

#[derive(Clone)]
pub(crate) struct ContactCardDetails {
    pub(crate) name: String,
    pub(crate) phone: Option<String>,
}

impl ContactCardDetails {
    pub(crate) fn valid(&self) -> bool {
        valid_card_name(&self.name) && self.phone.as_deref().is_none_or(valid_phone)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut budget = CARD_NAME + 16;
        let name =
            String::from_utf8(bytes(input, 1, CARD_NAME, &mut budget)?).map_err(|_| invalid())?;
        let phone = String::from_utf8(bytes(input, 0, 16, &mut budget)?).map_err(|_| invalid())?;
        let details = Self {
            name,
            phone: (!phone.is_empty()).then_some(phone),
        };
        details.valid().then_some(details).ok_or_else(invalid)
    }
    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        write_bytes(output, self.name.as_bytes())?;
        write_bytes(output, self.phone.as_deref().unwrap_or("").as_bytes())
    }
}

#[derive(Clone)]
pub(crate) struct ContactCardReply {
    pub(crate) query: ContactCardQuery,
    pub(crate) details: Option<ContactCardDetails>,
}

impl ContactCardReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = ContactCardQuery::read(input)?;
        let details = match array::<1>(input)?[0] {
            0 => None,
            1 => Some(ContactCardDetails::read(input)?),
            _ => return Err(invalid()),
        };
        Ok(Self { query, details })
    }
    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.query.valid() {
            return Err(invalid());
        }
        self.query.write(output)?;
        if let Some(details) = &self.details {
            output.write_all(&[1])?;
            details.write(output)
        } else {
            output.write_all(&[0])
        }
    }
}
