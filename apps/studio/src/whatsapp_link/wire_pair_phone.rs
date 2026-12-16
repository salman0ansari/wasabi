//! Private startup number and expiring response, for one confirmed link only.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{array, boot_ns, bytes, invalid, phone_digits, write_bytes};

pub(crate) struct OwnPhone(String);

impl OwnPhone {
    pub(crate) fn parse(number: String) -> Option<Self> {
        phone_digits(&number)?;
        Some(Self(number))
    }

    #[allow(dead_code, reason = "only Studio displays the reviewed input")]
    pub(crate) fn international(&self) -> &str {
        &self.0
    }

    #[allow(dead_code, reason = "only the companion supplies the SDK number")]
    pub(crate) fn digits(&self) -> &str {
        &self.0[1..]
    }

    #[allow(
        dead_code,
        reason = "the reviewed number is consumed only by the companion"
    )]
    pub(crate) fn into_digits(mut self) -> String {
        self.0.remove(0); // The constructor verified the ASCII + prefix.
        self.0
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let number = String::from_utf8(bytes(input, 8, 16, &mut 16)?).map_err(|_| invalid())?;
        Self::parse(number).ok_or_else(invalid)
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        write_bytes(output, self.0.as_bytes())
    }
}

const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTVWXYZ";
const CODE_LIFE_NS: u64 = 180_000_000_000;

#[derive(Clone)]
pub(crate) struct PhoneCode {
    code: [u8; 8],
    until_ns: u64,
}

impl PhoneCode {
    #[allow(dead_code, reason = "only the companion sees the SDK callback")]
    pub(crate) fn issued(value: &str, validity: Duration, attempt_until_ns: u64) -> Option<Self> {
        let code: [u8; 8] = value.as_bytes().try_into().ok()?;
        let now = boot_ns()?;
        let until_ns = now
            .checked_add(u64::try_from(validity.as_nanos()).ok()?.min(CODE_LIFE_NS))?
            .min(attempt_until_ns);
        let issued = Self { code, until_ns };
        (issued.valid() && until_ns > now).then_some(issued)
    }

    #[allow(dead_code, reason = "only Studio paints the private code for approval")]
    pub(crate) fn text(&self) -> &str {
        std::str::from_utf8(&self.code).expect("validated ASCII pairing code")
    }

    pub(crate) fn remaining(&self) -> Option<Duration> {
        let left = self.until_ns.checked_sub(boot_ns()?)?;
        (1..=CODE_LIFE_NS)
            .contains(&left)
            .then_some(Duration::from_nanos(left))
    }

    fn valid(&self) -> bool {
        self.until_ns > 0 && self.code.iter().all(|byte| ALPHABET.contains(byte))
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let value = Self {
            code: array(input)?,
            until_ns: u64::from_be_bytes(array(input)?),
        };
        value.valid().then_some(value).ok_or_else(invalid)
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.code)?;
        output.write_all(&self.until_ns.to_be_bytes())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PhonePairEnd {
    Unavailable,
    Expired,
    BackOff(u64),
    AccountMismatch,
}

impl PhonePairEnd {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            1 => Ok(Self::Unavailable),
            2 => Ok(Self::Expired),
            3 => {
                let seconds = u64::from_be_bytes(array(input)?);
                (seconds != 0)
                    .then_some(Self::BackOff(seconds))
                    .ok_or_else(invalid)
            }
            4 => Ok(Self::AccountMismatch),
            _ => Err(invalid()),
        }
    }

    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Unavailable => output.write_all(&[1]),
            Self::Expired => output.write_all(&[2]),
            Self::BackOff(seconds) if seconds != 0 => {
                output.write_all(&[3])?;
                output.write_all(&seconds.to_be_bytes())
            }
            Self::AccountMismatch => output.write_all(&[4]),
            Self::BackOff(_) => Err(invalid()),
        }
    }
}
