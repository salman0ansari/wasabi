//! One allowlisted terminal classification from the owned companion.
//! Raw stanzas, codes, text, URLs, tokens and account identifiers never enter
//! this record. A usable wait is only an SDK-provided duration on boot time.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{array, boot_ns, invalid};

const MAX_WAIT_NS: u64 = 30 * 24 * 60 * 60 * 1_000_000_000;

#[derive(Clone, Copy)]
pub(crate) struct ReportedWait(u64);

impl ReportedWait {
    #[allow(
        dead_code,
        reason = "only the companion receives a duration from the SDK"
    )]
    fn from_server(duration: Duration) -> Option<Self> {
        let nanos = u64::try_from(duration.as_nanos()).ok()?;
        if !(1..=MAX_WAIT_NS).contains(&nanos) {
            return None;
        }
        Some(Self(boot_ns()?.checked_add(nanos)?))
    }

    #[allow(dead_code, reason = "only Studio presents the remaining restriction")]
    pub(crate) fn remaining(self) -> Option<Duration> {
        let nanos = self.0.saturating_sub(boot_ns()?);
        (nanos <= MAX_WAIT_NS).then_some(Duration::from_nanos(nanos))
    }

    fn valid(self) -> bool {
        self.0 != 0 && boot_ns().is_none_or(|now| self.0.saturating_sub(now) <= MAX_WAIT_NS)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LinkEnd {
    DeviceRemoved,
    SessionReplaced,
    AuthenticationRefused,
    AccountLocked,
    ClientOutdated,
    ServiceUnavailable,
    ConnectionInterrupted,
    StreamClosed,
    IdentityUnverified,
    RateLimited,
    TemporaryRestriction(Option<ReportedWait>),
}

impl LinkEnd {
    #[allow(
        dead_code,
        reason = "only the companion receives the typed temporary restriction"
    )]
    pub(crate) fn temporary(duration: Duration) -> Self {
        Self::TemporaryRestriction(ReportedWait::from_server(duration))
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(match array::<1>(input)?[0] {
            1 => Self::DeviceRemoved,
            2 => Self::SessionReplaced,
            3 => Self::AuthenticationRefused,
            4 => Self::AccountLocked,
            5 => Self::ClientOutdated,
            6 => Self::ServiceUnavailable,
            7 => Self::ConnectionInterrupted,
            8 => Self::StreamClosed,
            9 => Self::IdentityUnverified,
            10 => Self::RateLimited,
            11 => Self::TemporaryRestriction(None),
            12 => {
                let wait = ReportedWait(u64::from_be_bytes(array(input)?));
                if !wait.valid() {
                    return Err(invalid());
                }
                Self::TemporaryRestriction(Some(wait))
            }
            _ => return Err(invalid()),
        })
    }

    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        let tag = match self {
            Self::DeviceRemoved => 1,
            Self::SessionReplaced => 2,
            Self::AuthenticationRefused => 3,
            Self::AccountLocked => 4,
            Self::ClientOutdated => 5,
            Self::ServiceUnavailable => 6,
            Self::ConnectionInterrupted => 7,
            Self::StreamClosed => 8,
            Self::IdentityUnverified => 9,
            Self::RateLimited => 10,
            Self::TemporaryRestriction(None) => 11,
            Self::TemporaryRestriction(Some(wait)) => {
                if !wait.valid() {
                    return Err(invalid());
                }
                output.write_all(&[12])?;
                return output.write_all(&wait.0.to_be_bytes());
            }
        };
        output.write_all(&[tag])
    }
}
