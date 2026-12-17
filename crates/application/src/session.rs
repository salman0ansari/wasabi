//! Process-local authority for one already selected account/link generation.
//! Opening this gate never dials or reads a provider. Only the account actor
//! reports authenticated outcomes; UI and fixture composition are separate.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::SeqCst},
};
use wasabi_domain::{AccountId, FixedDispatchKey, LinkGeneration, Scope};

mod closing;
pub use closing::{JoinedDeviceConflict, RetirementAck, RetirementRequest};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkOwner {
    pub account: AccountId,
    pub generation: LinkGeneration,
}

impl LinkOwner {
    pub fn owns(self, scope: Scope) -> bool {
        self.account == scope.account && self.generation == scope.generation
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Locked,
    Paused,
    Connecting,
    Online,
    Closing,
    RelinkRequired,
}

#[derive(Default)]
struct Epoch {
    online: AtomicBool,
}

/// A fresh opaque process-local attempt. It is not serializable and cannot
/// claim another account's authentication or reactivate a retired attempt.
#[derive(Clone)]
pub struct ReconnectTicket(Arc<Epoch>);

enum Link {
    Paused,
    Connecting(ReconnectTicket),
    Online(ReconnectTicket),
    Closing(closing::Closing),
    Removed,
}

pub struct SessionGate {
    owner: LinkOwner,
    unlocked: bool,
    vault: Option<Arc<AtomicBool>>,
    link: Link,
}

#[derive(Clone)]
pub(super) struct VaultReadPermit {
    scope: Scope,
    opened: Arc<AtomicBool>,
}

impl VaultReadPermit {
    pub(super) fn live_for(&self, scope: Scope) -> bool {
        self.scope == scope && self.opened.load(SeqCst)
    }
}

#[derive(Clone)]
pub(crate) struct VaultAccountPermit {
    owner: LinkOwner,
    opened: Arc<AtomicBool>,
}

impl PartialEq for VaultAccountPermit {
    fn eq(&self, other: &Self) -> bool {
        self.owner == other.owner && Arc::ptr_eq(&self.opened, &other.opened)
    }
}

impl Eq for VaultAccountPermit {}

impl VaultAccountPermit {
    pub(super) fn live(&self) -> bool {
        self.opened.load(SeqCst)
    }

    pub(super) fn live_for_owner(&self, owner: LinkOwner) -> bool {
        self.owner == owner && self.live()
    }
}

pub(crate) struct DispatchPermit {
    key: FixedDispatchKey,
    epoch: Arc<Epoch>,
}

impl DispatchPermit {
    pub(crate) fn live(&self, key: FixedDispatchKey) -> bool {
        self.key == key && self.epoch.online.load(SeqCst)
    }
}

impl SessionGate {
    /// The composition root must already have selected the exact saved link.
    /// This process-local type does not prove keyring or protocol-store access.
    pub fn new(owner: LinkOwner) -> Self {
        Self {
            owner,
            unlocked: false,
            vault: None,
            link: Link::Paused,
        }
    }

    pub fn status(&self) -> Status {
        if !self.unlocked {
            return Status::Locked;
        }
        match self.link {
            Link::Paused => Status::Paused,
            Link::Connecting(_) => Status::Connecting,
            Link::Online(_) => Status::Online,
            Link::Closing(_) => Status::Closing,
            Link::Removed => Status::RelinkRequired,
        }
    }

    /// Only after the application has unlocked this exact account vault.
    /// This does not start a connection or resume effects.
    pub fn unlock(&mut self) {
        if !self.unlocked {
            self.vault = Some(Arc::new(AtomicBool::new(true)));
            self.unlocked = true;
        }
    }

    pub fn lock(&mut self) {
        self.unlocked = false;
        if let Some(opened) = self.vault.take() {
            opened.store(false, SeqCst);
        }
        self.pause();
    }

    pub fn pause(&mut self) {
        match &self.link {
            Link::Connecting(ticket) | Link::Online(ticket) => {
                ticket.0.online.store(false, SeqCst);
                self.link = Link::Paused;
            }
            Link::Closing(_) => self.link = Link::Paused,
            Link::Paused | Link::Removed => (),
        }
    }

    /// One explicit reconnect intent for the exact selected saved link.
    pub fn begin_reconnect(&mut self) -> Option<ReconnectTicket> {
        if !self.unlocked || !matches!(self.link, Link::Paused) {
            return None;
        }
        let ticket = ReconnectTicket(Arc::new(Epoch::default()));
        self.link = Link::Connecting(ticket.clone());
        Some(ticket)
    }

    pub fn observe_authenticated(&mut self, ticket: &ReconnectTicket, actual: LinkOwner) -> bool {
        if !self.unlocked
            || !matches!(&self.link, Link::Connecting(current) if same_epoch(current, ticket))
        {
            return false;
        }
        if self.owner != actual {
            self.pause();
            return false;
        }
        ticket.0.online.store(true, SeqCst);
        self.link = Link::Online(ticket.clone());
        true
    }

    pub fn observe_disconnected(&mut self, ticket: &ReconnectTicket) -> bool {
        if !self.current(ticket) {
            return false;
        }
        self.pause();
        true
    }

    /// For positive device-removal evidence only, not a reconnect failure or
    /// a generic logout label. This exact selected generation cannot resume.
    /// A composition root must persist confirmed removal before future opens.
    pub fn observe_device_removed(&mut self, ticket: &ReconnectTicket, actual: LinkOwner) -> bool {
        if self.owner != actual || !self.current(ticket) {
            return false;
        }
        ticket.0.online.store(false, SeqCst);
        self.link = Link::Removed;
        true
    }

    pub(super) fn local_read_permit(&self, scope: Scope) -> Option<VaultReadPermit> {
        if !self.unlocked || !self.owner.owns(scope) {
            return None;
        }
        Some(VaultReadPermit {
            scope,
            opened: self.vault.as_ref()?.clone(),
        })
    }

    pub(super) fn local_read_current(&self, permit: &VaultReadPermit, scope: Scope) -> bool {
        self.unlocked
            && permit.live_for(scope)
            && self.owner.owns(scope)
            && self
                .vault
                .as_ref()
                .is_some_and(|opened| Arc::ptr_eq(opened, &permit.opened))
    }

    pub(super) fn local_vault(&self) -> Option<VaultAccountPermit> {
        if !self.unlocked {
            return None;
        }
        let opened = self.vault.as_ref()?.clone();
        if !opened.load(SeqCst) {
            return None;
        }
        Some(VaultAccountPermit {
            owner: self.owner,
            opened,
        })
    }

    pub(super) fn local_vault_owner(&self, permit: &VaultAccountPermit) -> Option<LinkOwner> {
        (self.local_vault()? == *permit).then_some(self.owner)
    }

    pub(super) fn online_for(&self, scope: Scope) -> bool {
        self.unlocked && self.owner.owns(scope) && matches!(self.link, Link::Online(_))
    }

    pub(super) fn permit(&self, key: FixedDispatchKey) -> Option<DispatchPermit> {
        if !self.online_for(key.scope) {
            return None;
        }
        let Link::Online(ticket) = &self.link else {
            return None;
        };
        Some(DispatchPermit {
            key,
            epoch: ticket.0.clone(),
        })
    }

    pub(super) fn capture_allowed(&self, ticket: &ReconnectTicket, scope: Scope) -> bool {
        self.online_for(scope) && self.current(ticket)
    }

    fn current(&self, ticket: &ReconnectTicket) -> bool {
        matches!(&self.link, Link::Connecting(current) | Link::Online(current)
            if same_epoch(current, ticket))
    }
}

fn same_epoch(a: &ReconnectTicket, b: &ReconnectTicket) -> bool {
    Arc::ptr_eq(&a.0, &b.0)
}

impl Drop for SessionGate {
    fn drop(&mut self) {
        self.lock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasabi_domain::{ChatId, ContentId, OperationId};

    fn owner(n: u8, generation: u64) -> LinkOwner {
        LinkOwner {
            account: AccountId::new([n; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
        }
    }

    fn key(owner: LinkOwner, chat: u8, operation: u8) -> FixedDispatchKey {
        FixedDispatchKey {
            scope: Scope {
                account: owner.account,
                generation: owner.generation,
                chat: ChatId::new([chat; 16]).unwrap(),
            },
            operation: OperationId::new([operation; 16]).unwrap(),
            content: ContentId::new([12; 16]).unwrap(),
        }
    }

    #[test]
    fn only_a_current_proven_epoch_grants_the_exact_original_operation() {
        let who = owner(1, 4);
        let mut session = SessionGate::new(who);
        assert_eq!(session.status(), Status::Locked);
        assert!(session.begin_reconnect().is_none());
        session.unlock();
        assert_eq!(session.status(), Status::Paused);
        let unproven = session.begin_reconnect().unwrap();
        assert!(!session.observe_authenticated(&unproven, owner(1, 5)));
        assert_eq!(session.status(), Status::Paused);
        let first = session.begin_reconnect().unwrap();
        assert!(!session.observe_authenticated(&unproven, who));
        assert!(session.observe_authenticated(&first, who));
        let exact = key(who, 2, 3);
        let permit = session.permit(exact).unwrap();
        assert!(permit.live(exact));
        assert!(!permit.live(key(who, 2, 4)));
        assert!(!permit.live(key(who, 3, 3)));
        assert!(session.permit(key(owner(9, 4), 2, 3)).is_none());
        assert!(session.permit(key(owner(1, 5), 2, 3)).is_none());

        session.lock();
        assert!(!permit.live(exact));
        session.unlock();
        assert!(!session.observe_authenticated(&first, who));
        let current = session.begin_reconnect().unwrap();
        assert!(session.observe_authenticated(&current, who));
        assert!(!session.observe_disconnected(&first));
        assert!(!permit.live(exact));
        assert!(session.permit(exact).unwrap().live(exact));
    }

    #[test]
    fn removal_is_terminal_for_this_generation_and_drop_withdraws_authority() {
        let who = owner(1, 4);
        let exact = key(who, 2, 3);
        let mut session = SessionGate::new(who);
        session.unlock();
        let ticket = session.begin_reconnect().unwrap();
        assert!(session.observe_authenticated(&ticket, who));
        assert!(!session.observe_device_removed(&ticket, owner(2, 4)));
        let permit = session.permit(exact).unwrap();
        assert!(session.observe_device_removed(&ticket, who));
        assert!(!permit.live(exact));
        session.lock();
        session.unlock();
        assert_eq!(session.status(), Status::RelinkRequired);
        assert!(session.begin_reconnect().is_none());

        let mut replacement = SessionGate::new(owner(1, 5));
        replacement.unlock();
        let ticket = replacement.begin_reconnect().unwrap();
        assert!(replacement.observe_authenticated(&ticket, owner(1, 5)));
        let next = key(owner(1, 5), 2, 3);
        let permit = replacement.permit(next).unwrap();
        drop(replacement);
        assert!(!permit.live(next));
    }
}
