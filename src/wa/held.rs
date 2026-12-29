//! What arrives while nothing can be saved, such as on a full disk. WhatsApp
//! doesn't send it again, so it waits here, in order, until it can be.
use std::collections::VecDeque;

use super::*;

/// How long until it is tried again.
const AGAIN: Duration = Duration::from_secs(5);
/// How often at most the user hears of it.
const REMIND: Duration = Duration::from_secs(60);

pub(super) const TOLD: &str = "wasabi can’t save to the disk, which may be full. \
     New messages wait until there is room: don’t close wasabi before.";

#[derive(Default)]
pub(super) struct Held {
    events: VecDeque<Arc<Event>>,
    told: Option<tokio::time::Instant>,
    tried: Option<tokio::time::Instant>,
}

/// Whether trouble like this passes: it lies with the disk, not with what was
/// to be saved.
pub(super) fn passes(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::*;
    error.chain().any(|e| {
        e.downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            .is_some_and(|code| {
                matches!(
                    code,
                    DiskFull | SystemIoFailure | DatabaseBusy | DatabaseLocked | CannotOpen
                )
            })
    })
}

/// Whether anything of it is to be kept. The others tell of the connection,
/// which is another one by then.
fn lasts(event: &Event) -> bool {
    !matches!(
        event,
        Event::PairingQrCode(_)
            | Event::PairingCode { .. }
            | Event::PairSuccess(_)
            | Event::Connected(_)
            | Event::Disconnected(_)
            | Event::LoggedOut(_)
    )
}

impl Held {
    /// Handle an event, or keep it for later: also when others already wait,
    /// as it may change what they bring.
    pub(super) fn event(
        &mut self,
        event: &Arc<Event>,
        store: &mut Store,
        ui: &UiSender<Update>,
        files: &mut files::Files,
    ) -> Result<Option<End>> {
        let lasts = lasts(event);
        if lasts && !self.events.is_empty() {
            self.events.push_back(event.clone());
            return Ok(None);
        }
        let result = on_event(event, store, ui, files);
        if let Err(e) = &result
            && lasts
            && passes(e)
        {
            self.events.push_back(event.clone());
            self.tried = Some(tokio::time::Instant::now());
        }
        result
    }

    /// Try again. True once nothing waits any more.
    pub(super) fn retry(
        &mut self,
        store: &mut Store,
        ui: &UiSender<Update>,
        files: &mut files::Files,
    ) -> bool {
        self.tried = Some(tokio::time::Instant::now());
        if store.write(|w| w.set_meta("disk", "works")).is_err() {
            return false;
        }
        while let Some(event) = self.events.front() {
            match on_event(event, store, ui, files) {
                Err(e) if passes(&e) => return false,
                Err(e) => log::error!("could not store a WhatsApp event: {e:#}"),
                Ok(_) => {}
            }
            self.events.pop_front();
        }
        self.told = None;
        true
    }

    /// When to try again, if anything waits or something wasn't saved.
    pub(super) fn next(&self) -> Option<tokio::time::Instant> {
        let waits = self.told.is_some() || !self.events.is_empty();
        Some(self.tried.filter(|_| waits)? + AGAIN)
    }

    /// Say that nothing can be saved, though not every time.
    pub(super) fn tell(&mut self, ui: &UiSender<Update>) {
        let now = tokio::time::Instant::now();
        self.tried.get_or_insert(now);
        if self.told.is_none_or(|at| now - at >= REMIND) {
            self.told = Some(now);
            let _ = ui.unbounded_send(Update::Problem(TOLD.into()));
        }
    }

    /// The session ended with these not yet looked at.
    pub(super) fn keep(&mut self, events: &mut UnboundedReceiver<Arc<Event>>) {
        while let Ok(event) = events.try_recv() {
            if lasts(&event) {
                self.events.push_back(event);
            }
        }
        self.tried = Some(tokio::time::Instant::now());
    }
}
