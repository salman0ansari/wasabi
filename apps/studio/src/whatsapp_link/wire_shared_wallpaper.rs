//! A bounded replacement snapshot of optional live solid backgrounds.
//! There are no URLs, image bytes, keys, account names or provider JIDs here.
use std::io::{self, Read, Write};

use super::{Scope, array, invalid};

pub(crate) const MAX_SHARED_WALLPAPERS: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SharedWallpaper {
    pub(crate) peer: Scope,
    pub(crate) version_ms: i64,
    pub(crate) light: u32,
    pub(crate) dark: u32,
}

fn relative_luminance(argb: u32) -> f64 {
    let [_, r, g, b] = argb.to_be_bytes();
    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

impl SharedWallpaper {
    fn valid(self, scope: Scope) -> bool {
        self.peer != [0; 32] && self.peer != scope && self.version_ms > 0 && self.supported()
    }

    pub(crate) fn supported(self) -> bool {
        // The live reading pane's dark/light text colors remain unchanged.
        // Decline translucent or low-contrast colors, rather than silently
        // changing the swatch the peer actually sent.
        self.light >> 24 == 255
            && self.dark >> 24 == 255
            && relative_luminance(self.light) >= 0.80
            && relative_luminance(self.dark) <= 0.055
    }
}

fn valid(scope: Scope, rows: &[SharedWallpaper]) -> bool {
    scope != [0; 32]
        && rows.len() <= MAX_SHARED_WALLPAPERS
        && rows.iter().enumerate().all(|(i, row)| {
            row.valid(scope) && rows[..i].iter().all(|other| other.peer != row.peer)
        })
}

pub(super) fn read(input: &mut impl Read) -> io::Result<(Scope, Vec<SharedWallpaper>)> {
    let scope = array(input)?;
    let n = usize::from(array::<1>(input)?[0]);
    if n > MAX_SHARED_WALLPAPERS {
        return Err(invalid());
    }
    let mut rows = Vec::with_capacity(n);
    for _ in 0..n {
        rows.push(SharedWallpaper {
            peer: array(input)?,
            version_ms: i64::from_be_bytes(array(input)?),
            light: u32::from_be_bytes(array(input)?),
            dark: u32::from_be_bytes(array(input)?),
        });
    }
    valid(scope, &rows)
        .then_some((scope, rows))
        .ok_or_else(invalid)
}

pub(super) fn write(
    out: &mut impl Write,
    scope: Scope,
    rows: &[SharedWallpaper],
) -> io::Result<()> {
    if !valid(scope, rows) {
        return Err(invalid());
    }
    out.write_all(&scope)?;
    out.write_all(&[rows.len() as u8])?;
    for row in rows {
        out.write_all(&row.peer)?;
        out.write_all(&row.version_ms.to_be_bytes())?;
        out.write_all(&row.light.to_be_bytes())?;
        out.write_all(&row.dark.to_be_bytes())?;
    }
    Ok(())
}
