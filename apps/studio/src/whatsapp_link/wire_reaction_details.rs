//! A pure local account/chat correlation request. Only sealed routes and
//! opaque actor tokens cross this pipe; no message text or contact names.
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
};

use super::{Scope, array, bytes, invalid, write_bytes};

const MAX_CONTACTS: usize = 96;
const MAX_CAPSULE: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReactionActorTicket {
    pub(crate) sequence: u64,
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
    pub(crate) group: bool,
}

impl ReactionActorTicket {
    fn valid(self) -> bool {
        self.sequence != 0 && self.account != [0; 32] && self.peer != [0; 32]
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let account = array(input)?;
        let peer = array(input)?;
        let group = match array::<1>(input)?[0] {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        };
        let ticket = Self {
            sequence,
            account,
            peer,
            group,
        };
        ticket.valid().then_some(ticket).ok_or_else(invalid)
    }

    fn write(self, out: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.account)?;
        out.write_all(&self.peer)?;
        out.write_all(&[u8::from(self.group)])
    }

    fn valid_peers(self, mut peers: impl ExactSizeIterator<Item = Scope>) -> bool {
        let size = peers.len();
        if size > MAX_CONTACTS || (!self.group && size > 1) {
            return false;
        }
        let mut previous = None;
        peers.all(|peer| {
            if peer == [0; 32]
                || (!self.group && peer != self.peer)
                || previous.is_some_and(|old| old >= peer)
            {
                return false;
            }
            previous = Some(peer);
            true
        })
    }
}

pub(crate) struct ReactionActorRequest {
    pub(crate) ticket: ReactionActorTicket,
    pub(crate) chat_route: Vec<u8>,
    pub(crate) contacts: Vec<(Scope, Vec<u8>)>,
}

impl ReactionActorRequest {
    pub(crate) fn valid(&self) -> bool {
        self.ticket.valid()
            && (29..=MAX_CAPSULE).contains(&self.chat_route.len())
            && self
                .ticket
                .valid_peers(self.contacts.iter().map(|(peer, _)| *peer))
            && self
                .contacts
                .iter()
                .all(|(_, route)| (29..=MAX_CAPSULE).contains(&route.len()))
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = ReactionActorTicket::read(input)?;
        let count = usize::from(array::<1>(input)?[0]);
        if count > MAX_CONTACTS || (!ticket.group && count > 1) {
            return Err(invalid());
        }
        let mut budget = (count + 1) * MAX_CAPSULE;
        let chat_route = bytes(input, 29, MAX_CAPSULE, &mut budget)?;
        let mut contacts = Vec::with_capacity(count);
        for _ in 0..count {
            contacts.push((array(input)?, bytes(input, 29, MAX_CAPSULE, &mut budget)?));
        }
        let request = Self {
            ticket,
            chat_route,
            contacts,
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        self.ticket.write(out)?;
        out.write_all(&[self.contacts.len() as u8])?;
        write_bytes(out, &self.chat_route)?;
        for (peer, cap) in &self.contacts {
            out.write_all(peer)?;
            write_bytes(out, cap)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct ReactionActorBindings {
    pub(crate) own: Scope,
    pub(crate) contacts: Vec<(Scope, Scope)>,
}

impl ReactionActorBindings {
    fn valid(&self, ticket: ReactionActorTicket) -> bool {
        self.own != [0; 32]
            && ticket.valid_peers(self.contacts.iter().map(|(peer, _)| *peer))
            && self
                .contacts
                .iter()
                .all(|(_, actor)| *actor != [0; 32] && *actor != self.own)
            && self
                .contacts
                .iter()
                .map(|(_, actor)| *actor)
                .collect::<BTreeSet<_>>()
                .len()
                == self.contacts.len()
    }
}

#[derive(Clone)]
pub(crate) struct ReactionActorReply {
    pub(crate) ticket: ReactionActorTicket,
    pub(crate) bindings: Option<ReactionActorBindings>,
}

impl ReactionActorReply {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let ticket = ReactionActorTicket::read(input)?;
        let bindings = match array::<1>(input)?[0] {
            0 => None,
            1 => {
                let own = array(input)?;
                let count = usize::from(array::<1>(input)?[0]);
                if count > MAX_CONTACTS || (!ticket.group && count > 1) {
                    return Err(invalid());
                }
                let mut contacts = Vec::with_capacity(count);
                for _ in 0..count {
                    contacts.push((array(input)?, array(input)?));
                }
                let bindings = ReactionActorBindings { own, contacts };
                if !bindings.valid(ticket) {
                    return Err(invalid());
                }
                Some(bindings)
            }
            _ => return Err(invalid()),
        };
        Ok(Self { ticket, bindings })
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.ticket.write(out)?;
        let Some(bound) = &self.bindings else {
            return out.write_all(&[0]);
        };
        if !bound.valid(self.ticket) {
            return Err(invalid());
        }
        out.write_all(&[1])?;
        out.write_all(&bound.own)?;
        out.write_all(&[bound.contacts.len() as u8])?;
        for (peer, actor) in &bound.contacts {
            out.write_all(peer)?;
            out.write_all(actor)?;
        }
        Ok(())
    }
}
