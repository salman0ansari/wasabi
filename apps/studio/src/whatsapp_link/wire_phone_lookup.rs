//! A single phone query and an opaque direct route. No raw address in results.
use std::io::{self, Read, Write};

use super::{Scope, array, bytes, invalid, write_bytes};

const MIN_DIGITS: usize = 7;
const MAX_DIGITS: usize = 15;

pub(crate) fn phone_digits(number: &str) -> Option<&str> {
    let digits = number.strip_prefix('+')?;
    ((MIN_DIGITS..=MAX_DIGITS).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit()))
    .then_some(digits)
}

pub(crate) struct PhoneQuery {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
    pub(crate) number: String,
}

impl PhoneQuery {
    pub(super) fn valid(&self) -> bool {
        self.sequence != 0 && self.scope != [0; 32] && phone_digits(&self.number).is_some()
    }
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut budget = MAX_DIGITS + 1;
        let query = Self {
            sequence: u64::from_be_bytes(array(input)?),
            scope: array(input)?,
            number: String::from_utf8(bytes(input, MIN_DIGITS + 1, MAX_DIGITS + 1, &mut budget)?)
                .map_err(|_| invalid())?,
        };
        query.valid().then_some(query).ok_or_else(invalid)
    }
    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.scope)?;
        write_bytes(output, self.number.as_bytes())
    }
}

#[derive(Clone)]
pub(crate) struct PhoneRoute {
    pub(crate) peer: Scope,
    pub(crate) proven_alias: Option<Scope>,
    pub(crate) route: Vec<u8>,
}

impl PhoneRoute {
    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && self
                .proven_alias
                .is_none_or(|alias| alias != self.peer && alias != [0; 32])
    }
}

#[derive(Clone)]
pub(crate) enum PhoneOutcome {
    Verified(PhoneRoute),
    NoExact,
    Unavailable,
}
impl PhoneOutcome {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            1 => {
                let peer = array(input)?;
                let alias: Scope = array(input)?;
                let route = PhoneRoute {
                    peer,
                    proven_alias: (alias != [0; 32]).then_some(alias),
                    route: bytes(input, 29, 96, &mut 96)?,
                };
                route
                    .valid()
                    .then_some(Self::Verified(route))
                    .ok_or_else(invalid)
            }
            2 => Ok(Self::NoExact),
            3 => Ok(Self::Unavailable),
            _ => Err(invalid()),
        }
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Verified(route) if route.valid() => {
                output.write_all(&[1])?;
                output.write_all(&route.peer)?;
                output.write_all(&route.proven_alias.unwrap_or([0; 32]))?;
                write_bytes(output, &route.route)
            }
            Self::NoExact => output.write_all(&[2]),
            Self::Unavailable => output.write_all(&[3]),
            _ => Err(invalid()),
        }
    }
}
