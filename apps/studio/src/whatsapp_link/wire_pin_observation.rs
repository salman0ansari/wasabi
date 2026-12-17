//! Opaque own-message pin observations, never provider addresses, IDs or payloads.
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
};

use super::{Scope, array, invalid};

pub(crate) const PIN_OBSERVATIONS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum PinObservedAction {
    Hours24 = 1,
    Days7 = 2,
    Days30 = 3,
    Unpinned = 4,
}

impl PinObservedAction {
    fn read(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::Hours24),
            2 => Ok(Self::Days7),
            3 => Ok(Self::Days30),
            4 => Ok(Self::Unpinned),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PinObservation {
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) action: PinObservedAction,
}

fn valid(scope: Scope, rows: &[PinObservation]) -> bool {
    let mut seen = BTreeSet::new();
    scope != [0; 32]
        && rows.len() <= PIN_OBSERVATIONS
        && rows.iter().all(|row| {
            row.peer != [0; 32]
                && row.peer != scope
                && row.key != [0; 32]
                && seen.insert((row.peer, row.key))
        })
}

pub(super) fn read(input: &mut impl Read) -> io::Result<(Scope, Vec<PinObservation>)> {
    let scope = array(input)?;
    let count = usize::from(array::<1>(input)?[0]);
    if count > PIN_OBSERVATIONS {
        return Err(invalid());
    }
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        rows.push(PinObservation {
            peer: array(input)?,
            key: array(input)?,
            action: PinObservedAction::read(array::<1>(input)?[0])?,
        });
    }
    valid(scope, &rows)
        .then_some((scope, rows))
        .ok_or_else(invalid)
}

pub(super) fn write(
    output: &mut impl Write,
    scope: Scope,
    rows: &[PinObservation],
) -> io::Result<()> {
    if !valid(scope, rows) {
        return Err(invalid());
    }
    output.write_all(&scope)?;
    output.write_all(&[rows.len() as u8])?;
    for row in rows {
        output.write_all(&row.peer)?;
        output.write_all(&row.key)?;
        output.write_all(&[row.action as u8])?;
    }
    Ok(())
}
