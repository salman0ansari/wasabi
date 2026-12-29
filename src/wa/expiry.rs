//! Reading how long a message lasts, and who keeps one.
use super::*;
use waproto::protobuf::Message as _;

/// The disappearing-message timer a message was sent with, in seconds.
pub fn timer_of(raw: &[u8]) -> Option<u32> {
    let message = wa::Message::decode_from_slice(raw).ok()?;
    message.context_info()?.expiration.filter(|&s| s > 0)
}

/// Whether this choice keeps a message; None if it says neither.
pub(super) fn keeps(choice: Option<wa::KeepType>) -> Option<bool> {
    match choice? {
        wa::KeepType::KeepForAll => Some(true),
        wa::KeepType::UndoKeepForAll => Some(false),
        _ => None,
    }
}

/// The soonest that the messages due are looked for again: the computer may
/// have slept meanwhile, which timers here don't notice.
const LOOK: Duration = Duration::from_secs(60);

/// Remove what is due. Returns when to look again, if anything is to go.
pub(super) fn sweep(store: &mut Store, ui: &UiSender<Update>) -> Option<Duration> {
    match remove_due(store, ui) {
        Ok(next) => next.map(|secs| Duration::from_secs(secs.max(1) as u64).min(LOOK)),
        Err(e) => {
            // The disk may be full: everything else goes on.
            log::error!("could not remove disappearing messages: {e:#}");
            Some(LOOK)
        }
    }
}

/// The seconds left until the next one goes.
fn remove_due(store: &mut Store, ui: &UiSender<Update>) -> Result<Option<i64>> {
    let now = chrono::Utc::now().timestamp();
    let mut next = store.next_expiry()?;
    if next.is_some_and(|at| at <= now) {
        let gone = store.write(|w| w.expire(now))?;
        log::info!("{gone} message(s) disappeared");
        let _ = ui.unbounded_send(Update::DataChanged);
        store.checkpoint()?;
        next = store.next_expiry()?;
    }
    Ok(next.map(|at| at - now))
}
