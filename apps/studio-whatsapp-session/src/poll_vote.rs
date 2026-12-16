//! One authenticated, newly saved ordinary incoming poll. Raw creator,
//! stanza identity and secret remain short-lived in this SDK worker.
use std::{
    collections::VecDeque,
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use whatsapp_rust::{
    Jid, MessageId, MessageRef, MessageSecret, PollRef,
    prelude::{Client, InboundMessage},
    types::message::AddressingMode,
};

use crate::{
    group_details::{connected, fresh_metadata},
    polls::matching_group_routing,
    protocol_store::{GroupActionFence, MessageFenceKind, WorkerStore},
    relations::{local, message_id},
    text::{Routes, direct, group_can_post, group_jid},
    wire::{
        MediaKey, Mutation, MutationAction, Poll, PollVoteCommand, PollVoteOutcome, PollVoteTarget,
        Scope, Text, member_review_live,
    },
};

pub(crate) const CAPACITY: usize = 32; // per direct/group class
const LIFETIME: Duration = Duration::from_secs(15 * 60);

pub(crate) struct Capability {
    target: PollVoteTarget,
    event: Scope,
    chat: Jid,
    creator: Jid,
    mode: Option<AddressingMode>,
    id: MessageId,
    secret: MessageSecret,
    poll: Poll,
    expires: Instant,
}

fn in_mode(actor: &Jid, mode: AddressingMode) -> bool {
    match mode {
        AddressingMode::Pn => actor.is_pn(),
        AddressingMode::Lid => actor.is_lid(),
    }
}

fn own_in_mode(client: &Client, mode: AddressingMode) -> Option<Jid> {
    match mode {
        AddressingMode::Pn => client.pn(),
        AddressingMode::Lid => client.lid(),
    }
    .as_ref()
    .and_then(direct)
    .filter(|own| in_mode(own, mode))
}

impl Capability {
    pub(crate) fn capture(
        routes: &Routes,
        account: Scope,
        row: &Text,
        source: &InboundMessage,
    ) -> Option<Self> {
        let poll = row.poll.as_ref()?;
        let reference = row.reference.as_ref()?;
        let identity = reference.identity;
        let origin = &source.info.source;
        if origin.is_from_me
            || reference.forwarded
            || reference.quote.is_some()
            || !message_id(source.info.id.as_str())
        {
            return None;
        }
        let creator = direct(&origin.sender)?;
        let (chat, mode, group_author) = match (origin.is_group, row.group_author.as_ref()) {
            (true, Some(author)) => {
                let chat = group_jid(&origin.chat)?;
                let mode = origin.addressing_mode?;
                if !in_mode(&creator, mode)
                    || routes.group_author_key(&account, &chat, &creator) != author.actor
                {
                    return None;
                }
                // Only the original authenticated primary participant
                // is signed into this capability; never use sender_alt.
                (chat, Some(mode), Some(author.actor))
            }
            (false, None) if direct(&origin.chat).as_ref() == Some(&creator) => {
                (creator.clone(), None, None)
            }
            _ => return None,
        };
        if routes.peer(&account, &chat.to_string()) != row.peer
            || routes.message_reference(&account, &row.peer, &creator, source.info.id.as_str())
                != identity
        {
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
        // The native E2E creation's messageSecret is the vote key. Do
        // not choose between different current and legacy representations.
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
                group_author,
            },
            event: row.event,
            chat,
            creator,
            mode,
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
            && routes.peer(&self.target.account, &self.chat.to_string()) == self.target.peer
            && if let Some(mode) = self.mode {
                self.chat.is_group()
                    && in_mode(&self.creator, mode)
                    && own_in_mode(client, mode).is_some()
            } else {
                self.chat == self.creator
                    && (!self.creator.is_lid()
                        || client
                            .lid()
                            .is_some_and(|jid| direct(&jid).is_some_and(|exact| exact.is_lid())))
            }
    }

    fn fence_key(&self, routes: &Routes) -> Scope {
        if self.target.is_group() {
            // Group/id holds conservatively block the same stanza even if
            // a later delivery presents a different creator namespace. The
            // exact creator still authorizes this vote; it is not guessed
            // from the fence. A rare ID collision is denied rather than replayed.
            routes.digest(
                b"one-ordinary-group-poll-vote/v1",
                &[
                    &self.target.account,
                    &self.target.peer,
                    self.id.as_str().as_bytes(),
                ],
            )
        } else {
            // Preserve the existing direct vote's permanent non-replay key.
            routes.digest(
                b"one-direct-poll-vote/v1",
                &[
                    &self.target.account,
                    &self.target.peer,
                    &self.target.identity,
                ],
            )
        }
    }

    fn pending(&self, store: &WorkerStore, routes: &Routes) -> io::Result<bool> {
        let item = self.fence_key(routes);
        if self.target.is_group() {
            store.message_action_pending(MessageFenceKind::GroupPollVote, item)
        } else {
            store.direct_poll_pending(item)
        }
    }

    fn reserve(&self, store: &WorkerStore, routes: &Routes) -> io::Result<GroupActionFence> {
        let item = self.fence_key(routes);
        if self.target.is_group() {
            store.reserve_message_action(
                MessageFenceKind::GroupPollVote,
                self.target.account,
                item,
                0,
            )
        } else {
            store.reserve_direct_poll(self.target.account, item)
        }
    }

    pub(crate) async fn submit(
        self,
        client: Arc<Client>,
        routes: Arc<Routes>,
        store: Arc<WorkerStore>,
        command: PollVoteCommand,
    ) -> PollVoteOutcome {
        use PollVoteOutcome::{HandedToConnection, Unavailable, Unknown};
        let live = || {
            self.live(&client, &routes)
                && (!self.target.is_group() || member_review_live(command.group_until_ns))
        };
        if !command.valid() || command.choices == 0 || !self.matches(&command) || !live() {
            return Unavailable;
        }
        if self.target.is_group()
            && !matches!(store.group_leave_attempted(self.target.peer), Ok(false))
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
        let Ok(message) = MessageRef::new(&self.chat, self.id.clone(), Some(&self.creator), false)
        else {
            return Unavailable;
        };
        let Ok(poll) = PollRef::new(message, &self.creator, &self.secret) else {
            return Unavailable;
        };
        match self.pending(&store, &routes) {
            Ok(false) => (),
            Ok(true) => return Unknown,
            Err(_) => return Unavailable,
        }
        // Unlike a local availability check, this exact group query runs
        // only after a separately confirmed vote, never during review.
        let membership = if let Some(mode) = self.mode {
            let Some((metadata, own)) =
                fresh_metadata(&client, &routes, self.target.account, &self.chat).await
            else {
                return Unavailable;
            };
            if !live()
                || metadata.addressing_mode != mode
                || !group_can_post(
                    &metadata,
                    &self.chat,
                    command.group_subject.as_deref(),
                    true,
                )
                || own_in_mode(&client, mode).as_ref() != Some(&metadata.participants[own].jid)
                || metadata
                    .participants
                    .iter()
                    .filter(|member| member.jid == self.creator)
                    .take(2)
                    .count()
                    != 1
            {
                return Unavailable;
            }
            Some((metadata, own, mode))
        } else {
            None
        };
        let Ok(hold) = self.reserve(&store, &routes) else {
            return Unavailable;
        };
        if let Some((metadata, own, mode)) = &membership {
            // The pinned vote uses cache-preferred group fanout. Match it
            // against the fresh exact current roster and ensure the SDK's
            // voter namespace never needs PN/LID fallback.
            if !live()
                || !matching_group_routing(&client, &self.chat, metadata).await
                || !live()
                || own_in_mode(&client, *mode).as_ref() != Some(&metadata.participants[*own].jid)
            {
                return if hold.release().is_ok() {
                    Unavailable
                } else {
                    Unknown
                };
            }
        } else if !live() {
            let _ = hold.release();
            return Unavailable;
        }

        // One normal typed handoff. Keep the exact hold after invoking the
        // SDK, including timeout/disconnect, regardless of choice changes.
        let api = client.polls();
        let result =
            tokio::time::timeout(Duration::from_secs(35), api.vote(&poll, &selected)).await;
        if let Ok(Ok(sent)) = result
            && sent.to == self.chat
            && message_id(sent.message_id.as_str())
            && sent
                .message
                .poll_update_message
                .as_option()
                .and_then(|vote| vote.poll_creation_message_key.as_option())
                .is_some_and(|key| {
                    key.from_me == Some(false)
                        && key.id.as_deref() == Some(self.id.as_str())
                        && key.remote_jid.as_deref() == Some(self.chat.to_string().as_str())
                        && if self.target.is_group() {
                            key.participant.as_deref() == Some(self.creator.to_string().as_str())
                        } else {
                            key.participant.is_none()
                        }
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
            item.group == target.is_group()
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
            let group = candidate.target.is_group();
            if self
                .0
                .iter()
                .filter(|entry| entry.target.is_group() == group)
                .count()
                >= CAPACITY
                && let Some(position) = self
                    .0
                    .iter()
                    .position(|entry| entry.target.is_group() == group)
            {
                let _ = self.0.remove(position);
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
                && (!entry.target.is_group()
                    || matches!(store.group_leave_attempted(entry.target.peer), Ok(false)))
                && matches!(entry.pending(store, routes), Ok(false))
        })
    }

    pub(crate) fn take(&mut self, command: &PollVoteCommand) -> Option<Capability> {
        self.prune();
        let position = self.0.iter().position(|entry| entry.matches(command))?;
        self.0.remove(position)
    }
}
