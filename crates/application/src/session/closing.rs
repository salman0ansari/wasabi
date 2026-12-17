//! Bounded settlement of one already selected link attempt. A generic stop
//! must withdraw effects immediately, yet its joined supervisor may still
//! carry a stronger typed terminal outcome. No runtime or timer is started.

use std::{sync::atomic::Ordering::SeqCst, time::Duration};

use super::{Link, LinkOwner, ReconnectTicket, SessionGate, same_epoch};

const SETTLEMENT_LIMIT: Duration = Duration::from_secs(2);

pub(super) struct Closing {
    ticket: ReconnectTicket,
    previously_authenticated: bool,
    observed_at: Duration,
    deadline: Duration,
    retirement_requested: bool,
}

impl Closing {
    fn live_at(&self, now: Duration) -> bool {
        self.observed_at <= now && now < self.deadline
    }
}

/// A typed fact supplied by the trusted connector only after its exact run
/// joins with an authenticated DeviceRemoved conflict. Generic disconnect,
/// logout, replacement, numeric stream errors, another device's roster
/// update and pairing are not this fact. The selected saved account, device,
/// generation and attempt must already have been verified by that connector.
/// No caller maps a real SDK event in this library.
pub struct JoinedDeviceConflict {
    owner: LinkOwner,
    ticket: ReconnectTicket,
}

impl JoinedDeviceConflict {
    pub fn from_verified_join(owner: LinkOwner, ticket: &ReconnectTicket) -> Self {
        Self {
            owner,
            ticket: ticket.clone(),
        }
    }
}

/// One process-local attempt-bound request. It is not a saved record,
/// provider command, or permission to remove account data.
pub struct RetirementRequest {
    owner: LinkOwner,
    ticket: ReconnectTicket,
    issued_at: Duration,
}

impl RetirementRequest {
    pub fn owner(&self) -> LinkOwner {
        self.owner
    }

    /// Trusted writer boundary: consume only after it has verified the saved
    /// account and device generation and durably committed that retirement.
    /// A failed/ambiguous write cannot produce acknowledgment. No persistent
    /// writer is implemented here.
    pub fn acknowledge_durable(self) -> RetirementAck {
        RetirementAck(self)
    }
}

/// Scoped reply to an exact one-use request. Never serializable or used for
/// another epoch, even for the same persisted device generation.
pub struct RetirementAck(RetirementRequest);

impl SessionGate {
    /// Notify transport stop on the exact current attempt. Revoke existing
    /// dispatch permits before any caller waits for the joined disposition.
    /// 'now' and closing_deadline use a single injected monotonic clock,
    /// not wall-clock time or a provider cadence. Call finish_closing when
    /// the outcome is known or by that deadline. Unrepresentable time safely
    /// falls back to Paused and holds no proof.
    pub fn begin_closing(&mut self, ticket: &ReconnectTicket, now: Duration) -> bool {
        let previously_authenticated = match &self.link {
            Link::Online(current) if same_epoch(current, ticket) => true,
            Link::Connecting(current) if same_epoch(current, ticket) => false,
            _ => return false,
        };
        ticket.0.online.store(false, SeqCst);
        self.link = match now.checked_add(SETTLEMENT_LIMIT) {
            Some(deadline) => Link::Closing(Closing {
                ticket: ticket.clone(),
                previously_authenticated,
                observed_at: now,
                deadline,
                retirement_requested: false,
            }),
            None => Link::Paused,
        };
        true
    }

    pub fn closing_deadline(&self, ticket: &ReconnectTicket) -> Option<Duration> {
        match &self.link {
            Link::Closing(closing) if same_epoch(&closing.ticket, ticket) => Some(closing.deadline),
            _ => None,
        }
    }

    /// Admit one local retirement write after exact joined device-removal
    /// evidence, and only for an attempt already authenticated before stop.
    /// Passing a stale or foreign fact is inert.
    pub fn retirement_request(
        &mut self,
        ticket: &ReconnectTicket,
        now: Duration,
        conflict: JoinedDeviceConflict,
    ) -> Option<RetirementRequest> {
        let Link::Closing(closing) = &mut self.link else {
            return None;
        };
        if self.owner != conflict.owner
            || !same_epoch(&closing.ticket, ticket)
            || !same_epoch(&closing.ticket, &conflict.ticket)
            || !closing.previously_authenticated
            || !closing.live_at(now)
            || closing.retirement_requested
        {
            return None;
        }
        closing.retirement_requested = true;
        Some(RetirementRequest {
            owner: self.owner,
            ticket: closing.ticket.clone(),
            issued_at: now,
        })
    }

    /// Resolve the held Closing attempt. Ordinary end, absent proof,
    /// uncommitted/unknown result, or expired clock returns to Paused, never
    /// relinks or reconnects. An external composer must still check any saved
    /// retirement before every future reconnect/open, including after a race
    /// or crash. A foreign or already discarded attempt cannot change state.
    pub fn finish_closing(
        &mut self,
        ticket: &ReconnectTicket,
        now: Duration,
        retirement_ack: Option<RetirementAck>,
    ) -> bool {
        let Link::Closing(closing) = &self.link else {
            return false;
        };
        if !same_epoch(&closing.ticket, ticket) {
            return false;
        }
        let retired = closing.retirement_requested
            && closing.live_at(now)
            && retirement_ack.is_some_and(|RetirementAck(ack)| {
                self.owner == ack.owner
                    && same_epoch(&closing.ticket, &ack.ticket)
                    && ack.issued_at <= now
            });
        self.link = if retired { Link::Removed } else { Link::Paused };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Status;
    use wasabi_domain::{
        AccountId, ChatId, ContentId, FixedDispatchKey, LinkGeneration, OperationId, Scope,
    };

    fn instant(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn owner(n: u8, generation: u64) -> LinkOwner {
        LinkOwner {
            account: AccountId::new([n; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
        }
    }

    fn selected() -> LinkOwner {
        owner(1, 7)
    }

    fn dispatch_key() -> FixedDispatchKey {
        FixedDispatchKey {
            scope: Scope {
                account: selected().account,
                generation: selected().generation,
                chat: ChatId::new([2; 16]).unwrap(),
            },
            operation: OperationId::new([3; 16]).unwrap(),
            content: ContentId::new([4; 16]).unwrap(),
        }
    }

    fn online() -> (SessionGate, ReconnectTicket) {
        let mut gate = SessionGate::new(selected());
        gate.unlock();
        let ticket = gate.begin_reconnect().unwrap();
        assert!(gate.observe_authenticated(&ticket, selected()));
        (gate, ticket)
    }

    fn joined(ticket: &ReconnectTicket) -> JoinedDeviceConflict {
        JoinedDeviceConflict::from_verified_join(selected(), ticket)
    }

    #[test]
    fn stop_revokes_existing_effects_before_waiting_and_blocks_reconnect() {
        let (mut gate, ticket) = online();
        let key = dispatch_key();
        let outstanding = gate.permit(key).unwrap();
        assert!(outstanding.live(key));
        assert!(gate.begin_closing(&ticket, instant(20)));
        assert_eq!(gate.status(), Status::Closing);
        assert_eq!(gate.closing_deadline(&ticket), Some(instant(2_020)));
        assert!(gate.permit(key).is_none());
        assert!(!gate.capture_allowed(&ticket, key.scope));
        assert!(!gate.observe_device_removed(&ticket, selected()));
        assert!(!outstanding.live(key));
        assert!(gate.begin_reconnect().is_none());
        assert!(!gate.observe_authenticated(&ticket, selected()));
        assert!(!gate.begin_closing(&ticket, instant(1_000)));
        assert_eq!(gate.closing_deadline(&ticket), Some(instant(2_020)));
        assert!(gate.finish_closing(&ticket, instant(2_020), None));
        assert_eq!(gate.status(), Status::Paused);
        assert!(gate.begin_reconnect().is_some());
        assert!(!outstanding.live(key));
    }

    #[test]
    fn joined_current_device_plus_exact_durable_ack_is_terminal() {
        let (mut gate, ticket) = online();
        assert!(gate.begin_closing(&ticket, instant(20)));
        assert!(
            gate.retirement_request(&ticket, instant(14), joined(&ticket))
                .is_none()
        );
        for different in [owner(1, 8), owner(2, 7)] {
            let wrong = JoinedDeviceConflict::from_verified_join(different, &ticket);
            assert!(
                gate.retirement_request(&ticket, instant(21), wrong)
                    .is_none()
            );
        }
        let request = gate
            .retirement_request(&ticket, instant(25), joined(&ticket))
            .unwrap();
        assert!(request.owner() == selected());
        assert!(
            gate.retirement_request(&ticket, instant(26), joined(&ticket))
                .is_none()
        );
        assert!(gate.finish_closing(&ticket, instant(27), Some(request.acknowledge_durable())));
        assert_eq!(gate.status(), Status::RelinkRequired);
        gate.lock();
        gate.unlock();
        assert!(gate.begin_reconnect().is_none());
    }

    #[test]
    fn stale_lock_pause_attempt_and_cross_attempt_ack_cannot_retire_current() {
        for explicit_lock in [false, true] {
            let (mut gate, first) = online();
            assert!(gate.begin_closing(&first, instant(20)));
            let ack = gate
                .retirement_request(&first, instant(21), joined(&first))
                .unwrap()
                .acknowledge_durable();
            if explicit_lock {
                gate.lock();
                gate.unlock();
            } else {
                gate.pause();
            }
            let current = gate.begin_reconnect().unwrap();
            assert!(gate.observe_authenticated(&current, selected()));
            assert!(!gate.begin_closing(&first, instant(22)));
            assert!(gate.begin_closing(&current, instant(22)));
            assert!(!gate.finish_closing(&first, instant(22), None));
            assert!(
                gate.retirement_request(&current, instant(22), joined(&first))
                    .is_none()
            );
            assert!(
                gate.retirement_request(&current, instant(23), joined(&current))
                    .is_some()
            );
            assert!(gate.finish_closing(&current, instant(23), Some(ack)));
            assert_eq!(gate.status(), Status::Paused);
        }
    }

    #[test]
    fn expired_or_backwards_time_cannot_apply_even_an_exact_ack() {
        for late in [instant(24), instant(2_020), instant(2_021)] {
            let (mut gate, ticket) = online();
            assert!(gate.begin_closing(&ticket, instant(20)));
            let ack = gate
                .retirement_request(&ticket, instant(25), joined(&ticket))
                .unwrap()
                .acknowledge_durable();
            assert!(gate.finish_closing(&ticket, late, Some(ack)));
            assert_eq!(gate.status(), Status::Paused);
        }
        let (mut gate, ticket) = online();
        assert!(gate.begin_closing(&ticket, Duration::MAX));
        assert_eq!(gate.status(), Status::Paused);
        assert!(gate.closing_deadline(&ticket).is_none());
        assert!(gate.permit(dispatch_key()).is_none());
    }

    #[test]
    fn pre_auth_connection_end_or_uncommitted_removal_must_only_pause() {
        let mut gate = SessionGate::new(selected());
        gate.unlock();
        let pre_auth = gate.begin_reconnect().unwrap();
        assert!(gate.begin_closing(&pre_auth, instant(20)));
        assert!(
            gate.retirement_request(&pre_auth, instant(21), joined(&pre_auth))
                .is_none()
        );
        assert!(gate.finish_closing(&pre_auth, instant(21), None));
        assert_eq!(gate.status(), Status::Paused);
        let (mut gate, current) = online();
        assert!(gate.begin_closing(&current, instant(20)));
        let request = gate
            .retirement_request(&current, instant(21), joined(&current))
            .unwrap();
        assert!(gate.finish_closing(&current, instant(22), None));
        assert!(!gate.finish_closing(&current, instant(23), Some(request.acknowledge_durable())));
        assert_eq!(gate.status(), Status::Paused);
    }
}
