//! No device identities, keys or strings on this lane: only the existing
//! opaque account, exact request number and a short-lived total of other rows.
use std::{
    io::{self, Read, Write},
    time::Duration,
};

use super::{MAX_DEVICE_ENTRIES, Scope, array, boot_ns, invalid};
const DEVICE_SNAPSHOT_LIFE_NS: u64 = 45_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DeviceInventoryQuery {
    pub(crate) scope: Scope,
    pub(crate) sequence: u64,
}

impl DeviceInventoryQuery {
    pub(super) fn valid(self) -> bool {
        self.scope != [0; 32] && self.sequence != 0
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = Self {
            scope: array(input)?,
            sequence: u64::from_be_bytes(array(input)?),
        };
        query.valid().then_some(query).ok_or_else(invalid)
    }

    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.scope)?;
        output.write_all(&self.sequence.to_be_bytes())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DeviceSnapshot {
    pub(crate) other_companions: u8,
    until_ns: u64,
}

impl DeviceSnapshot {
    #[allow(
        dead_code,
        reason = "only the companion attests a fresh inventory response"
    )]
    pub(crate) fn observed(other_companions: u8) -> Option<Self> {
        let snapshot = Self {
            other_companions,
            until_ns: boot_ns()?.checked_add(DEVICE_SNAPSHOT_LIFE_NS)?,
        };
        snapshot.valid().then_some(snapshot)
    }

    pub(crate) fn remaining(self) -> Option<Duration> {
        let left = self.until_ns.checked_sub(boot_ns()?)?;
        (1..=DEVICE_SNAPSHOT_LIFE_NS)
            .contains(&left)
            .then_some(Duration::from_nanos(left))
    }

    fn valid(self) -> bool {
        self.other_companions <= MAX_DEVICE_ENTRIES - 2 && self.until_ns != 0
    }
}

#[derive(Clone)]
pub(crate) struct DeviceInventoryReply {
    pub(crate) query: DeviceInventoryQuery,
    pub(crate) snapshot: Option<DeviceSnapshot>,
}

impl DeviceInventoryReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = DeviceInventoryQuery::read(input)?;
        let snapshot = match array::<1>(input)?[0] {
            0 => None,
            1 => {
                let snapshot = DeviceSnapshot {
                    other_companions: array::<1>(input)?[0],
                    until_ns: u64::from_be_bytes(array(input)?),
                };
                if !snapshot.valid() {
                    return Err(invalid());
                }
                Some(snapshot)
            }
            _ => return Err(invalid()),
        };
        Ok(Self { query, snapshot })
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if self.snapshot.is_some_and(|snapshot| !snapshot.valid()) {
            return Err(invalid());
        }
        self.query.write(output)?;
        output.write_all(&[u8::from(self.snapshot.is_some())])?;
        if let Some(snapshot) = self.snapshot {
            output.write_all(&[snapshot.other_companions])?;
            output.write_all(&snapshot.until_ns.to_be_bytes())?;
        }
        Ok(())
    }
}
