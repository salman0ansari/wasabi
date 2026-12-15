//! SQLite-backed appearance and sidebar options. Edits are immediately
//! previewed, but only worker acknowledgments advance the saved baseline.
use std::time::{Duration, Instant};

use eframe::egui::{Context, Ui};
use wasabi_backend::{
    application::{Error, Ticket},
    desktop_preferences::{
        DesktopPreferenceChange, DesktopPreferenceOutcome, DesktopPreferences, DesktopTheme,
        SidebarWidth,
    },
};

use super::{Desktop, ThemeChoice};
use crate::durable_text::DurableText;

const RESIZE_SETTLE: Duration = Duration::from_millis(240);
const POLL: Duration = Duration::from_millis(24);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Values {
    theme: DesktopTheme,
    width: SidebarWidth,
}
impl From<DesktopPreferences> for Values {
    fn from(prefs: DesktopPreferences) -> Self {
        Self {
            theme: prefs.theme,
            width: prefs.sidebar_width,
        }
    }
}
impl Values {
    fn current(desktop: &Desktop) -> Self {
        let width = if desktop.width.is_finite() {
            let points = desktop
                .width
                .round()
                .clamp(f32::from(SidebarWidth::MIN), f32::from(SidebarWidth::MAX));
            SidebarWidth::new(points as u16).unwrap_or(SidebarWidth::DEFAULT)
        } else {
            SidebarWidth::DEFAULT
        };
        Self {
            theme: match desktop.theme {
                ThemeChoice::System => DesktopTheme::System,
                ThemeChoice::Light => DesktopTheme::Light,
                ThemeChoice::Dark => DesktopTheme::Dark,
            },
            width,
        }
    }

    fn set(self, desktop: &mut Desktop) {
        desktop.theme = match self.theme {
            DesktopTheme::System => ThemeChoice::System,
            DesktopTheme::Light => ThemeChoice::Light,
            DesktopTheme::Dark => ThemeChoice::Dark,
        };
        desktop.width = f32::from(self.width.points());
    }

    fn changes(self, base: Self) -> DesktopPreferenceChange {
        DesktopPreferenceChange {
            theme: (self.theme != base.theme).then_some(self.theme),
            sidebar_width: (self.width != base.width).then_some(self.width),
        }
    }
}

#[derive(Clone, Copy)]
enum Issue {
    Conflict,
    Full,
    Save,
    Unknown,
}
impl Issue {
    fn label(self) -> &'static str {
        match self {
            Self::Conflict => "The saved desktop settings changed. Choose which changes to keep.",
            Self::Full => "The local queue is full. Desktop changes have not been saved.",
            Self::Save => "Could not save desktop settings. Your changes are still visible here.",
            Self::Unknown => "Could not confirm desktop settings. Reopen to check what was saved.",
        }
    }
}

pub(in crate::shell) struct Sync {
    saved: DesktopPreferences,
    observed: Values,
    deadline: Instant,
    pending: Option<Ticket<DesktopPreferenceOutcome>>,
    issue: Option<Issue>,
}

impl Sync {
    pub(in crate::shell) fn new(saved: DesktopPreferences, desktop: &mut Desktop) -> Self {
        let observed = Values::from(saved);
        observed.set(desktop);
        Self {
            saved,
            observed,
            deadline: Instant::now(),
            pending: None,
            issue: None,
        }
    }

    pub(in crate::shell) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(in crate::shell) fn unsaved(&self) -> bool {
        self.observed != Values::from(self.saved) || self.unknown()
    }

    pub(in crate::shell) fn unknown(&self) -> bool {
        matches!(self.issue, Some(Issue::Unknown))
    }

    pub(in crate::shell) fn poll(
        &mut self,
        durable: &DurableText,
        desktop: &mut Desktop,
        ctx: &Context,
        flush: bool,
        discard: bool,
    ) {
        let now = Instant::now();
        let current = Values::current(desktop);
        if current != self.observed {
            let changed_theme = current.theme != self.observed.theme;
            self.observed = current;
            self.deadline = if changed_theme {
                now
            } else {
                now + RESIZE_SETTLE
            };
        }

        if let Some(result) = self.pending.as_ref().and_then(Ticket::poll) {
            self.pending = None;
            match result {
                Ok(DesktopPreferenceOutcome::Applied(saved)) => {
                    // A new drag/theme choice may already be showing. Its
                    // changes are compared to this acknowledged snapshot.
                    self.saved = saved;
                }
                Ok(DesktopPreferenceOutcome::Refresh(current)) => {
                    let local = self.observed.changes(self.saved.into());
                    self.saved = current;
                    // Preserve deliberate edits, never an unrelated stale field.
                    self.observed = Values {
                        theme: local.theme.unwrap_or(current.theme),
                        width: local.sidebar_width.unwrap_or(current.sidebar_width),
                    };
                    self.observed.set(desktop);
                    if self.unsaved() {
                        self.issue = Some(Issue::Conflict);
                    }
                    ctx.request_repaint();
                }
                Err(error) => self.issue = Some(issue(error)),
            }
        }

        if self.pending() {
            ctx.request_repaint_after(POLL);
        } else if !discard && self.unsaved() && self.issue.is_none() && (!desktop.dragging || flush)
        {
            if flush || now >= self.deadline {
                match durable.save_desktop_preferences(
                    self.saved.version,
                    self.observed.changes(self.saved.into()),
                ) {
                    Ok(ticket) => {
                        self.pending = Some(ticket);
                        ctx.request_repaint_after(POLL);
                    }
                    Err(error) => self.issue = Some(issue(error)),
                }
            } else {
                ctx.request_repaint_after(self.deadline - now);
            }
        }
    }

    pub(in crate::shell) fn notice(&mut self, ui: &mut Ui, desktop: &mut Desktop) {
        let Some(issue) = self.issue else { return };
        ui.horizontal_wrapped(|ui| {
            ui.label(issue.label());
            if !self.unknown() {
                let retry = if matches!(issue, Issue::Conflict) {
                    "Keep my settings"
                } else {
                    "Retry settings save"
                };
                if ui.button(retry).clicked() {
                    self.issue = None;
                    self.deadline = Instant::now();
                    ui.ctx().request_repaint();
                }
                if ui.button("Use saved settings").clicked() {
                    self.observed = self.saved.into();
                    self.observed.set(desktop);
                    self.issue = None;
                    ui.ctx().request_repaint();
                }
            }
        });
    }
}

fn issue(error: Error) -> Issue {
    match error {
        Error::QueueFull => Issue::Full,
        Error::WorkerClosed => Issue::Unknown,
        _ => Issue::Save,
    }
}
