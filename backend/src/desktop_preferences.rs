//! User-local desktop chrome only. The revision is opaque and profile-bound;
//! clients cannot apply another profile's version or clobber a newer edit.
use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{Error, Result, Store};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0011-desktop-preferences.sql");

#[repr(i64)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopTheme {
    #[default]
    System = 0,
    Light = 1,
    Dark = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidebarWidth(u16);
impl SidebarWidth {
    pub const MIN: u16 = 270;
    pub const MAX: u16 = 460;
    pub const DEFAULT: Self = Self(336);

    pub fn new(points: u16) -> Result<Self> {
        if (Self::MIN..=Self::MAX).contains(&points) {
            Ok(Self(points))
        } else {
            Err(Error::Invalid("desktop sidebar width"))
        }
    }

    pub fn points(self) -> u16 {
        self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DesktopPreferenceVersion {
    profile: [u8; 16],
    revision: i64,
}
impl DesktopPreferenceVersion {
    pub fn revision(self) -> i64 {
        self.revision
    }
}
impl fmt::Debug for DesktopPreferenceVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopPreferenceVersion")
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopPreferences {
    pub version: DesktopPreferenceVersion,
    pub theme: DesktopTheme,
    pub sidebar_width: SidebarWidth,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DesktopPreferenceChange {
    pub theme: Option<DesktopTheme>,
    pub sidebar_width: Option<SidebarWidth>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopPreferenceOutcome {
    Applied(DesktopPreferences),
    Refresh(DesktopPreferences),
}

fn read(conn: &Connection, profile: [u8; 16]) -> Result<DesktopPreferences> {
    let stored = conn
        .query_row(
            "SELECT revision,theme,sidebar_width FROM desktop_preferences WHERE singleton=1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, u16>(2)?,
                ))
            },
        )
        .optional()?;
    let (revision, theme, sidebar_width) = match stored {
        Some((revision @ 1..=i64::MAX, theme, width)) => {
            let theme = match theme {
                0 => DesktopTheme::System,
                1 => DesktopTheme::Light,
                2 => DesktopTheme::Dark,
                _ => return Err(Error::Invalid("persisted desktop theme")),
            };
            (revision, theme, SidebarWidth::new(width)?)
        }
        Some(_) => return Err(Error::Invalid("persisted desktop preference revision")),
        None => (0, DesktopTheme::System, SidebarWidth::DEFAULT),
    };
    Ok(DesktopPreferences {
        version: DesktopPreferenceVersion { profile, revision },
        theme,
        sidebar_width,
    })
}

impl Store {
    /// A missing singleton is the version-zero default; reading does not write.
    pub fn desktop_preferences(&self) -> Result<DesktopPreferences> {
        read(&self.conn, self.profile)
    }

    /// Atomically patches the supplied fields against the expected revision.
    /// Stale calls return the authoritative snapshot without changing anything.
    /// Returning to both defaults does not delete the revision (prevent ABA).
    pub fn update_desktop_preferences(
        &mut self,
        expected: DesktopPreferenceVersion,
        change: DesktopPreferenceChange,
    ) -> Result<DesktopPreferenceOutcome> {
        if expected.profile != self.profile || expected.revision < 0 {
            return Err(Error::Invalid("desktop preference version"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = read(&tx, self.profile)?;
        if old.version != expected {
            return Ok(DesktopPreferenceOutcome::Refresh(old));
        }
        let theme = change.theme.unwrap_or(old.theme);
        let sidebar_width = change.sidebar_width.unwrap_or(old.sidebar_width);
        if theme == old.theme && sidebar_width == old.sidebar_width {
            return Ok(DesktopPreferenceOutcome::Applied(old));
        }
        let revision = expected
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("desktop preference revision"))?;
        tx.execute(
            "INSERT INTO desktop_preferences(singleton,revision,theme,sidebar_width)
             VALUES(1,?1,?2,?3)
             ON CONFLICT(singleton) DO UPDATE SET
                 revision=excluded.revision,
                 theme=excluded.theme,
                 sidebar_width=excluded.sidebar_width",
            params![revision, theme as i64, sidebar_width.points()],
        )?;
        tx.commit()?;
        Ok(DesktopPreferenceOutcome::Applied(DesktopPreferences {
            version: DesktopPreferenceVersion {
                profile: self.profile,
                revision,
            },
            theme,
            sidebar_width,
        }))
    }
}

#[cfg(test)]
mod tests;
