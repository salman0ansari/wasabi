//! A short-lived capability from one authenticated, newly saved ordinary
//! incoming direct poll. The crypto/addressing stays in the SDK worker.
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

use whatsapp_rust::{
    MessageId, MessageRef, MessageSecret, PollRef,
    prelude::{Client, InboundMessage},
};

use crate::{
    group_details::connected,
    protocol_store::WorkerStore,
    relations::{local, message_id},
    text::{Routes, direct},
    wire::{
        MediaKey, Mutation, MutationAction, Poll, PollVoteCommand, PollVoteOutcome, PollVoteTarget,
        Scope, Text,
    },
};

pub(crate) const CAPACITY: usize = 32;
const LIFETIME: Duration = Duration::from_secs(15 * 60);

pub(crate) struct Capability {
    target: PollVoteTarget,
    event: Scope,
    creator: whatsapp_rust::Jid,
    id: MessageId,
    secret: MessageSecret,
    poll: Poll,
    expires: Instant,
}

impl Capability {
    pub(crate) fn capture(account: Scope, row: &Text, source: &InboundMessage) -> Option<Self> {
        let poll = row.poll.as_ref()?;
        let identity = row.reference.as_ref()?.identity;
        if row.group_author.is_some()
            || source.info.source.is_group
            || source.info.source.is_from_me
            || !message_id(source.info.id.as_str())
        {
            return None;
        }
        let creator = direct(&source.info.source.sender)?;
        if direct(&source.info.source.chat)? != creator {
            return None;
        }
        let message = &source.message;
        let bytes = message
            .message_context_info
            .as_option()?
            .message_secret
            .as_deref()?;
        let leaf = message
            .poll_creation_message
            .as_option()
            .or_else(|| message.poll_creation_message_v3.as_option())?;
        // The native E2E creation helper's messageSecret is the vote key. If
        // both representations are present, don't pick between unlike keys.
        if bytes == &[0; 32]
            || leaf
                .enc_key
                .as_deref()
                .is_some_and(|legacy| legacy != bytes)
        {
            return None;
        }
        Some(Self {
            target: PollVoteTarget {
                account,
                peer: row.peer,
                identity,
            },
            event: row.event,
            creator,
            id: MessageId::new(source.info.id.as_str()).ok()?,
            secret: MessageSecret::try_from(bytes).ok()?,
            poll: poll.clone(),
            expires: Instant::now() + LIFETIME,
        })
    }

    pub(crate) fn target(&self) -> PollVoteTarget {
        self.target
    }

    fn matches(&self, command: &PollVoteCommand) -> bool {
        self.target == command.target && self.poll == command.poll && self.expires > Instant::now()
    }

    fn live(&self, client: &Client, routes: &Routes) -> bool {
        self.expires > Instant::now()
            && connected(client, routes, self.target.account)
            && !local(client, &self.creator)
            && (!self.creator.is_lid()
                || client
                    .lid()
                    .is_some_and(|jid| direct(&jid).is_some_and(|exact| exact.is_lid())))
            && routes.peer(&self.target.account, &self.creator.to_string()) == self.target.peer
    }

    fn fence_key(&self, routes: &Routes) -> Scope {
        // One vote per exact poll from this companion, including uncertain
        // handoffs. Neither the secret nor choice labels are on disk.
        routes.digest(
            b"one-direct-poll-vote/v1",
            &[
                &self.target.account,
                &self.target.peer,
                &self.target.identity,
            ],
        )
    }

    pub(crate) async fn submit(
        self,
        client: Arc<Client>,
        routes: Arc<Routes>,
        store: Arc<WorkerStore>,
        command: PollVoteCommand,
    ) -> PollVoteOutcome {
        use PollVoteOutcome::{HandedToConnection, Unavailable, Unknown};
        if !command.valid()
            || command.choices == 0
            || !self.matches(&command)
            || !self.live(&client, &routes)
        {
            return Unavailable;
        }

        let selected: Vec<_> = self
            .poll
            .options
            .iter()
            .enumerate()
            .filter(|(index, _)| command.choices & (1u16 << *index) != 0)
            .map(|(_, option)| option.clone())
            .collect();
        let Ok(message) =
            MessageRef::new(&self.creator, self.id.clone(), Some(&self.creator), false)
        else {
            return Unavailable;
        };
        let Ok(poll) = PollRef::new(message, &self.creator, &self.secret) else {
            return Unavailable;
        };
        let item = self.fence_key(&routes);
        match store.direct_poll_pending(item) {
            Ok(false) => (),
            Ok(true) => return Unknown,
            Err(_) => return Unavailable,
        }
        let Ok(hold) = store.reserve_direct_poll(self.target.account, item) else {
            return Unavailable;
        };
        if !self.live(&client, &routes) {
            let _ = hold.release();
            return Unavailable;
        }

        let api = client.polls();
        let result =
            tokio::time::timeout(Duration::from_secs(35), api.vote(&poll, &selected)).await;
        if let Ok(Ok(sent)) = result
            && sent.to == self.creator
            && message_id(sent.message_id.as_str())
            && sent
                .message
                .poll_update_message
                .as_option()
                .and_then(|vote| vote.poll_creation_message_key.as_option())
                .is_some_and(|key| {
                    key.from_me == Some(false)
                        && key.participant.is_none()
                        && key.id.as_deref() == Some(self.id.as_str())
                        && key.remote_jid.as_deref() == Some(self.creator.to_string().as_str())
                })
            && self.live(&client, &routes)
        {
            return HandedToConnection;
        }
        Unknown
    }
}

pub(crate) fn invalidated(target: PollVoteTarget, account: Scope, events: &[Mutation]) -> bool {
    target.account == account
        && events.iter().any(|item| {
            !item.group
                && !item.own
                && item.peer == target.peer
                && item.target == target.identity
                && matches!(&item.action, MutationAction::Revoke)
        })
}

#[derive(Default)]
pub(crate) struct Cache(VecDeque<Capability>);

impl Cache {
    pub(crate) fn prune(&mut self) {
        let now = Instant::now();
        self.0.retain(|entry| entry.expires > now);
    }

    pub(crate) fn revoke(&mut self, invalidated: impl Fn(PollVoteTarget) -> bool) {
        self.0.retain(|entry| !invalidated(entry.target));
    }

    pub(crate) fn commit(&mut self, candidates: Vec<Capability>, saved: &[MediaKey]) {
        self.prune();
        for candidate in candidates {
            if !saved.contains(&(candidate.target.peer, candidate.event))
                || self.0.iter().any(|prior| prior.target == candidate.target)
            {
                continue;
            }
            if self.0.len() == CAPACITY {
                self.0.pop_front();
            }
            self.0.push_back(candidate);
        }
    }

    pub(crate) fn available(
        &mut self,
        client: &Client,
        routes: &Routes,
        store: &WorkerStore,
        command: &PollVoteCommand,
    ) -> bool {
        self.prune();
        self.0.iter().any(|entry| {
            entry.matches(command)
                && entry.live(client, routes)
                && matches!(
                    store.direct_poll_pending(entry.fence_key(routes)),
                    Ok(false)
                )
        })
    }

    pub(crate) fn take(&mut self, command: &PollVoteCommand) -> Option<Capability> {
        self.prune();
        let position = self.0.iter().position(|entry| entry.matches(command))?;
        self.0.remove(position)
    }
}
