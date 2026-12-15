//! Bounded desktop-preference tickets, using the same local SQLite owner.
//! A dropped response does not cancel an accepted preference update.
use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    Store,
    desktop_preferences::{
        DesktopPreferenceChange, DesktopPreferenceOutcome, DesktopPreferenceVersion,
        DesktopPreferences,
    },
};

pub(super) enum Request {
    Read(Reply<DesktopPreferences>),
    Update(
        DesktopPreferenceVersion,
        DesktopPreferenceChange,
        Reply<DesktopPreferenceOutcome>,
    ),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(reply) => {
                let _ = reply.send(store.desktop_preferences());
            }
            Self::Update(expected, change, reply) => {
                let _ = reply.send(store.update_desktop_preferences(expected, change));
            }
        }
    }
}

impl LocalApplication {
    pub fn desktop_preferences(&self) -> Result<Ticket<DesktopPreferences>> {
        self.submit(|reply| Command::DesktopPreferences(Request::Read(reply)))
    }

    pub fn update_desktop_preferences(
        &self,
        expected: DesktopPreferenceVersion,
        change: DesktopPreferenceChange,
    ) -> Result<Ticket<DesktopPreferenceOutcome>> {
        self.submit(|reply| Command::DesktopPreferences(Request::Update(expected, change, reply)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::{CAPACITY, Error, channel, sync_channel},
        desktop_preferences::{DesktopTheme, SidebarWidth},
    };
    use std::time::Duration;

    #[test]
    fn typed_ticket_poll_is_nonblocking_and_dropped_write_drains_on_close() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("app-desktop-prefs");
        let app = LocalApplication::start(path.clone()).unwrap();
        let initial = app.desktop_preferences().unwrap().wait().unwrap();
        let (resume, pause) = channel();
        let (ready, reached) = sync_channel(1);
        app.commands
            .as_ref()
            .unwrap()
            .send(Command::Hold(pause, ready))
            .unwrap();
        reached.recv_timeout(Duration::from_secs(1)).unwrap();
        let change = DesktopPreferenceChange {
            theme: Some(DesktopTheme::Dark),
            sidebar_width: Some(SidebarWidth::new(432).unwrap()),
        };
        let accepted = app
            .update_desktop_preferences(initial.version, change)
            .unwrap();
        assert!(accepted.poll().is_none());
        drop(accepted);
        let stale = app
            .update_desktop_preferences(
                initial.version,
                DesktopPreferenceChange {
                    theme: Some(DesktopTheme::Light),
                    sidebar_width: None,
                },
            )
            .unwrap();
        for _ in 2..CAPACITY {
            drop(app.desktop_preferences().unwrap());
        }
        assert!(matches!(
            app.update_desktop_preferences(initial.version, change),
            Err(Error::QueueFull)
        ));
        resume.send(()).unwrap();
        app.close().unwrap();
        let reopened = LocalApplication::start(path).unwrap();
        let current = reopened.desktop_preferences().unwrap().wait().unwrap();
        assert_eq!(
            (
                current.theme,
                current.sidebar_width.points(),
                current.version.revision()
            ),
            (DesktopTheme::Dark, 432, 1)
        );
        assert_eq!(
            stale.wait().unwrap(),
            DesktopPreferenceOutcome::Refresh(current)
        );
    }
}
