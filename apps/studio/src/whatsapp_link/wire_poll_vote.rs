//! Exact one-poll review/dispatch over the private pipe. Provider addressing
//! and message secret never cross it. A zero mask is a worker-local check only.
use std::io::{self, Read, Write};

use super::{
    POLL_OPTION, POLL_OPTIONS, POLL_QUESTION, Poll, Scope, array, bytes, invalid,
    valid_poll_group_subject, write_bytes,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PollVoteTarget {
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
    pub(crate) identity: Scope,
    pub(crate) group_author: Option<Scope>,
}

impl PollVoteTarget {
    pub(crate) fn is_group(self) -> bool {
        self.group_author.is_some()
    }

    fn valid(self) -> bool {
        [self.account, self.peer, self.identity]
            .iter()
            .all(|key| *key != [0; 32])
            && self.group_author.is_none_or(|author| author != [0; 32])
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let account = array(input)?;
        let peer = array(input)?;
        let identity = array(input)?;
        let author: Scope = array(input)?;
        let target = Self {
            account,
            peer,
            identity,
            group_author: (author != [0; 32]).then_some(author),
        };
        target.valid().then_some(target).ok_or_else(invalid)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.account)?;
        output.write_all(&self.peer)?;
        output.write_all(&self.identity)?;
        output.write_all(&self.group_author.unwrap_or([0; 32]))
    }
}

pub(crate) struct PollVoteCommand {
    pub(crate) sequence: u64,
    pub(crate) target: PollVoteTarget,
    pub(crate) choices: u16,
    pub(crate) poll: Poll,
    pub(crate) group_subject: Option<String>,
    pub(crate) group_until_ns: u64,
}

impl PollVoteCommand {
    pub(crate) fn valid(&self) -> bool {
        self.sequence != 0
            && self.target.valid()
            && self.poll.valid()
            && self.choices >> self.poll.options.len() == 0
            && self.choices.count_ones() <= u32::from(self.poll.selectable)
            && if self.target.is_group() {
                (self.choices == 0) == (self.group_until_ns == 0)
                    && self
                        .group_subject
                        .as_deref()
                        .is_none_or(valid_poll_group_subject)
            } else {
                self.group_until_ns == 0 && self.group_subject.is_none()
            }
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let target = PollVoteTarget::read(input)?;
        let choices = u16::from_be_bytes(array(input)?);
        let group_until_ns = u64::from_be_bytes(array(input)?);
        let mut subject_budget = 120;
        let subject =
            String::from_utf8(bytes(input, 0, 120, &mut subject_budget)?).map_err(|_| invalid())?;
        let mut budget = 8 + POLL_QUESTION + POLL_OPTIONS * (4 + POLL_OPTION);
        let poll = Poll::read(input, &mut budget)?.ok_or_else(invalid)?;
        let command = Self {
            sequence,
            target,
            choices,
            poll,
            group_subject: (!subject.is_empty()).then_some(subject),
            group_until_ns,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        self.target.write(output)?;
        output.write_all(&self.choices.to_be_bytes())?;
        output.write_all(&self.group_until_ns.to_be_bytes())?;
        write_bytes(
            output,
            self.group_subject.as_deref().unwrap_or_default().as_bytes(),
        )?;
        Poll::write(Some(&self.poll), output)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum PollVoteOutcome {
    Available = 1,
    Unavailable = 2,
    HandedToConnection = 3,
    Unknown = 4,
}

#[derive(Clone, Copy)]
pub(crate) struct PollVoteReply {
    pub(crate) sequence: u64,
    pub(crate) target: PollVoteTarget,
    pub(crate) outcome: PollVoteOutcome,
}

impl PollVoteReply {
    pub(super) fn valid(self) -> bool {
        self.sequence != 0 && self.target.valid()
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let target = PollVoteTarget::read(input)?;
        let outcome = match array::<1>(input)?[0] {
            1 => PollVoteOutcome::Available,
            2 => PollVoteOutcome::Unavailable,
            3 => PollVoteOutcome::HandedToConnection,
            4 => PollVoteOutcome::Unknown,
            _ => return Err(invalid()),
        };
        let reply = Self {
            sequence,
            target,
            outcome,
        };
        reply.valid().then_some(reply).ok_or_else(invalid)
    }

    pub(super) fn write(self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        self.target.write(output)?;
        output.write_all(&[self.outcome as u8])
    }
}
