//! Deterministic application-level test doubles. No server sockets, credentials or SDK types.
//! Use a fresh server per test. Each account has one simulated linked device.
#![forbid(unsafe_code)]
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

pub type User = u32;
pub type GroupId = u32;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Chat {
    Direct(User),
    Group(GroupId),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MessageKey {
    pub from: User,
    pub to: Chat,
    pub id: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Text(String),
    Attachment { mime: String, data: Vec<u8> },
}
impl From<&str> for Body {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Receipt {
    Delivered,
    Read,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Message(MessageKey, Body),
    Receipt(MessageKey, User, Receipt),
    Revoked(MessageKey),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Expired,
    InvalidLink,
    Offline,
    Permission,
    Missing,
    Conflict,
    Unknown,
    InvalidCursor,
}
pub type Answer<T> = Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    user: User,
    server: u64,
    generation: u64,
}
#[derive(Debug, Clone, Copy)]
pub struct PairCode {
    server: u64,
    number: u64,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    #[default]
    None,
    BeforeSend,
    AfterCommit,
}
#[derive(Default)]
struct Inbox {
    session: Option<Session>,
    offline: bool,
    events: Vec<Event>,
}
struct Group {
    owner: User,
    members: BTreeSet<User>,
    admins_only: bool,
}
struct Message {
    body: Option<Body>,
    audience: BTreeSet<User>,
    receipts: BTreeMap<User, Receipt>,
}

/// A local seam for a test-only adapter. Hold Session outside production state.
pub trait ChatPort {
    fn send(&mut self, session: Session, to: Chat, id: u64, body: Body) -> Answer<MessageKey>;
    fn sync(&self, session: Session, after: usize) -> Answer<Vec<Event>>;
    fn receipt(&mut self, session: Session, key: MessageKey, state: Receipt) -> Answer<()>;
    fn revoke(&mut self, session: Session, key: MessageKey) -> Answer<()>;
}

static NEXT_SERVER: AtomicU64 = AtomicU64::new(1);

pub struct MockServer {
    instance: u64,
    tick: u64,
    next: u64,
    codes: BTreeMap<u64, u64>,
    accounts: BTreeMap<User, Inbox>,
    groups: BTreeMap<GroupId, Group>,
    messages: BTreeMap<MessageKey, Message>,
    fault: Fault,
}
impl Default for MockServer {
    fn default() -> Self {
        Self {
            instance: NEXT_SERVER.fetch_add(1, Ordering::Relaxed),
            tick: 0,
            next: 0,
            codes: BTreeMap::new(),
            accounts: BTreeMap::new(),
            groups: BTreeMap::new(),
            messages: BTreeMap::new(),
            fault: Fault::None,
        }
    }
}

impl MockServer {
    pub fn advance(&mut self, seconds: u64) {
        self.tick = self.tick.saturating_add(seconds);
    }
    pub fn challenge(&mut self, ttl: u64) -> PairCode {
        self.next += 1;
        self.codes.insert(self.next, self.tick.saturating_add(ttl));
        PairCode {
            server: self.instance,
            number: self.next,
        }
    }
    /// Simulates phone consent. Single use, no real QR material.
    pub fn approve(&mut self, user: User, code: PairCode) -> Answer<Session> {
        if code.server != self.instance {
            return Err(Error::InvalidLink);
        }
        let end = self.codes.remove(&code.number).ok_or(Error::InvalidLink)?;
        if self.tick >= end {
            return Err(Error::Expired);
        }
        let s = Session {
            server: self.instance,
            user,
            generation: code.number,
        };
        self.accounts.entry(user).or_default().session = Some(s);
        Ok(s)
    }
    pub fn link(&mut self, user: User) -> Session {
        let code = self.challenge(60);
        self.approve(user, code).unwrap()
    }
    pub fn unlink(&mut self, user: User) {
        if let Some(a) = self.accounts.get_mut(&user) {
            a.session = None;
        }
    }
    pub fn set_offline(&mut self, user: User, offline: bool) {
        self.accounts.entry(user).or_default().offline = offline;
    }
    fn validate(&self, s: Session) -> Answer<()> {
        let acc = self.accounts.get(&s.user).ok_or(Error::InvalidLink)?;
        if acc.session != Some(s) {
            return Err(Error::InvalidLink);
        }
        if acc.offline {
            return Err(Error::Offline);
        }
        Ok(())
    }
    pub fn create_group(&mut self, owner: Session, id: GroupId, members: &[User]) -> Answer<()> {
        self.validate(owner)?;
        if self.groups.contains_key(&id) {
            return Err(Error::Conflict);
        }
        let mut all: BTreeSet<_> = members.iter().copied().collect();
        all.insert(owner.user);
        self.groups.insert(
            id,
            Group {
                owner: owner.user,
                members: all,
                admins_only: false,
            },
        );
        Ok(())
    }
    pub fn restrict(&mut self, owner: Session, id: GroupId, only_admins: bool) -> Answer<()> {
        self.validate(owner)?;
        let group = self.groups.get_mut(&id).ok_or(Error::Missing)?;
        if group.owner != owner.user {
            return Err(Error::Permission);
        }
        group.admins_only = only_admins;
        Ok(())
    }
    pub fn remove(&mut self, owner: Session, id: GroupId, user: User) -> Answer<()> {
        self.validate(owner)?;
        let group = self.groups.get_mut(&id).ok_or(Error::Missing)?;
        if group.owner != owner.user || user == owner.user {
            return Err(Error::Permission);
        }
        if !group.members.remove(&user) {
            return Err(Error::Missing);
        }
        Ok(())
    }
    pub fn fail_next(&mut self, fault: Fault) {
        self.fault = fault;
    }
    pub fn count(&self) -> usize {
        self.messages.len()
    }
    fn audience(&self, from: User, to: Chat) -> Answer<BTreeSet<User>> {
        match to {
            Chat::Direct(user) => Ok(BTreeSet::from([from, user])),
            Chat::Group(id) => {
                let g = self.groups.get(&id).ok_or(Error::Missing)?;
                if !g.members.contains(&from) || (g.admins_only && from != g.owner) {
                    return Err(Error::Permission);
                }
                Ok(g.members.clone())
            }
        }
    }
}
impl ChatPort for MockServer {
    fn send(&mut self, s: Session, to: Chat, id: u64, body: Body) -> Answer<MessageKey> {
        self.validate(s)?;
        let key = MessageKey {
            from: s.user,
            to,
            id,
        };
        let audience = self.audience(s.user, to)?;
        if let Some(prev) = self.messages.get(&key) {
            return if prev.body.as_ref() == Some(&body) {
                Ok(key)
            } else {
                Err(Error::Conflict)
            };
        }
        let fault = std::mem::take(&mut self.fault);
        if fault == Fault::BeforeSend {
            return Err(Error::Offline);
        }
        for peer in &audience {
            self.accounts
                .entry(*peer)
                .or_default()
                .events
                .push(Event::Message(key, body.clone()));
        }
        self.messages.insert(
            key,
            Message {
                body: Some(body),
                audience,
                receipts: BTreeMap::new(),
            },
        );
        if fault == Fault::AfterCommit {
            Err(Error::Unknown)
        } else {
            Ok(key)
        }
    }
    /// Acknowledgement is controlled by the caller's cursor. Replaying a cursor repeats events.
    fn sync(&self, s: Session, after: usize) -> Answer<Vec<Event>> {
        self.validate(s)?;
        self.accounts[&s.user]
            .events
            .get(after..)
            .map(|events| events.to_vec())
            .ok_or(Error::InvalidCursor)
    }
    fn receipt(&mut self, s: Session, key: MessageKey, state: Receipt) -> Answer<()> {
        self.validate(s)?;
        let msg = self.messages.get_mut(&key).ok_or(Error::Missing)?;
        if !msg.audience.contains(&s.user) || s.user == key.from || msg.body.is_none() {
            return Err(Error::Permission);
        }
        if msg
            .receipts
            .get(&s.user)
            .is_some_and(|&prior| prior >= state)
        {
            return Ok(());
        }
        msg.receipts.insert(s.user, state);
        self.accounts
            .get_mut(&key.from)
            .unwrap()
            .events
            .push(Event::Receipt(key, s.user, state));
        Ok(())
    }
    fn revoke(&mut self, s: Session, key: MessageKey) -> Answer<()> {
        self.validate(s)?;
        if s.user != key.from {
            return Err(Error::Permission);
        }
        let msg = self.messages.get_mut(&key).ok_or(Error::Missing)?;
        if msg.body.take().is_none() {
            return Ok(());
        }
        for user in &msg.audience {
            let events = &mut self.accounts.get_mut(user).unwrap().events;
            // Redact earlier copies in place so offsets remain stable even for offline readers.
            for old in events.iter_mut() {
                if matches!(old,Event::Message(k,_) if *k==key) {
                    *old = Event::Revoked(key);
                }
            }
            events.push(Event::Revoked(key));
        }
        Ok(())
    }
}

/// Synthetic recipient projection. Useful as an independent peer of the eventual app.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Peer {
    pub visible: BTreeMap<MessageKey, Body>,
    pub receipts: BTreeMap<(MessageKey, User), Receipt>,
    deleted: BTreeSet<MessageKey>,
}
impl Peer {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Revoked(key) => {
                self.deleted.insert(key);
                self.visible.remove(&key);
            }
            Event::Message(key, body) => {
                if !self.deleted.contains(&key) {
                    self.visible.entry(key).or_insert(body);
                }
            }
            Event::Receipt(key, by, r) => {
                self.receipts
                    .entry((key, by))
                    .and_modify(|old| *old = (*old).max(r))
                    .or_insert(r);
            }
        }
    }
    pub fn replay(&mut self, events: impl IntoIterator<Item = Event>) {
        for e in events {
            self.apply(e);
        }
    }
}
