//! Application updates belong to the installation, independent of chat/account.
use super::{
    Wasabi,
    prefs::{switch, two_lines},
    rt::{When, pill_button, work},
};
use rune::{El, col, row};
use semver::Version;
use std::time::Duration;

#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Version),
    Installing,
    Installed,
    Failed(String),
}

impl Wasabi {
    pub(super) fn start_updater(&mut self) {
        self.can_update = crate::updater::supported();
        if self.can_update && self.settings.auto_update {
            self.check_release();
        }
        if self.can_update {
            let app = self.app.clone();
            super::background().spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
                    app.update_if(|this, _| {
                        if this.settings.auto_update {
                            this.check_release();
                            true
                        } else {
                            false
                        }
                    });
                }
            });
        }
    }

    fn check_release(&mut self) {
        if matches!(
            self.release,
            State::Checking | State::Installing | State::Installed
        ) {
            return;
        }
        self.release = State::Checking;
        work(&self.app, crate::updater::check, |this, result, _| {
            this.release = match result {
                Ok(None) => State::Current,
                Ok(Some(version)) => State::Available(version),
                Err(e) => State::Failed(format!("Couldn’t check for updates: {e}")),
            };
            if this.settings.auto_update && this.can_update {
                this.install_release();
            }
        })
        .detach();
    }

    fn install_release(&mut self) {
        let State::Available(version) = &self.release else {
            return;
        };
        let version = version.clone();
        self.release = State::Installing;
        work(
            &self.app,
            move || crate::updater::install(&version),
            |this, result, _| {
                this.release = match result {
                    Ok(()) => State::Installed,
                    Err(e) => State::Failed(format!("Update failed: {e:#}")),
                };
            },
        )
        .detach();
    }

    pub(super) fn update_controls(&self) -> El {
        let status = match &self.release {
            State::Idle => "Stable releases from GitHub".into(),
            State::Checking => "Checking for updates…".into(),
            State::Current => "You’re up to date".into(),
            State::Available(v) if !self.can_update => format!(
                "Version {v} is available. Update through your original installation method."
            ),
            State::Available(v) => format!("Version {v} is available"),
            State::Installing if cfg!(windows) => {
                "Updating… Quit wasabi from the tray to finish installation.".into()
            }
            State::Installing => "Downloading, verifying and installing…".into(),
            State::Installed => "Update installed. Quit and reopen wasabi.".into(),
            State::Failed(error) => error.clone(),
        };
        let install = self.can_update && matches!(self.release, State::Available(_));
        col()
            .gap(12.)
            .child(two_lines("Application updates", status))
            .when(self.can_update, |d| {
                d.child(
                    row()
                        .gap(12.)
                        .center_y()
                        .child(two_lines(
                            "Automatic updates",
                            "Install stable releases on startup and check daily",
                        ))
                        .child(
                            switch(
                                "auto-update",
                                "Automatic updates",
                                self.settings.auto_update,
                            )
                            .on_press(|s: &mut Wasabi| {
                                s.settings.auto_update = !s.settings.auto_update;
                                s.save_settings();
                                if s.settings.auto_update {
                                    s.check_release();
                                }
                            }),
                        ),
                )
            })
            .when(
                !matches!(
                    self.release,
                    State::Checking | State::Installing | State::Installed
                ),
                |d| {
                    d.child(
                        pill_button(
                            "check-release",
                            if install {
                                "Install update"
                            } else {
                                "Check for updates"
                            },
                            None,
                        )
                        .on_press(move |s: &mut Wasabi| {
                            if install {
                                s.install_release();
                            } else {
                                s.check_release();
                            }
                        }),
                    )
                },
            )
    }
}
