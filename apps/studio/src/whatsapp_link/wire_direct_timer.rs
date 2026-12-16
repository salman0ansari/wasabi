//! Bounded passive snapshot. No content, raw identifier, timestamp or
//! message expiry crosses the Studio pipe.
use std::io::{self, Read, Write};

use super::{Scope, array, invalid};

pub(crate) const MAX_DIRECT_TIMERS: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum DirectTimerMode {
    Off = 1,
    Day = 2,
    Week = 3,
    NinetyDays = 4,
}

#[derive(Clone, Copy)]
pub(crate) struct DirectTimer {
    pub(crate) peer: Scope,
    pub(crate) mode: DirectTimerMode,
}

fn valid(account: Scope, rows: &[DirectTimer]) -> bool {
    account != [0; 32]
        && rows.len() <= MAX_DIRECT_TIMERS
        && rows
            .iter()
            .all(|row| row.peer != [0; 32] && row.peer != account)
        && rows.windows(2).all(|pair| pair[0].peer < pair[1].peer)
}

pub(super) fn read(input: &mut impl Read) -> io::Result<(Scope, Vec<DirectTimer>)> {
    let account = array(input)?;
    let count = usize::from(array::<1>(input)?[0]);
    if count > MAX_DIRECT_TIMERS {
        return Err(invalid());
    }
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let peer = array(input)?;
        let mode = match array::<1>(input)?[0] {
            1 => DirectTimerMode::Off,
            2 => DirectTimerMode::Day,
            3 => DirectTimerMode::Week,
            4 => DirectTimerMode::NinetyDays,
            _ => return Err(invalid()),
        };
        rows.push(DirectTimer { peer, mode });
    }
    valid(account, &rows)
        .then_some((account, rows))
        .ok_or_else(invalid)
}

pub(super) fn write(
    output: &mut impl Write,
    account: Scope,
    rows: &[DirectTimer],
) -> io::Result<()> {
    if !valid(account, rows) {
        return Err(invalid());
    }
    output.write_all(&account)?;
    output.write_all(&[rows.len() as u8])?;
    for row in rows {
        output.write_all(&row.peer)?;
        output.write_all(&[row.mode as u8])?;
    }
    Ok(())
}
