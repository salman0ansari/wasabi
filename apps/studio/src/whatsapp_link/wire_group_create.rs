//! Bounded reviewed group creation. Only sealed member/chat routes cross
//! the pipe; no raw identifiers, invitations or participant assumptions.
use super::{Scope, array, bytes, invalid, write_bytes};
use std::io::{self, Read, Write};

pub(crate) const MAX_NEW_GROUP_MEMBERS: usize = 8;
pub(crate) const MAX_NEW_GROUP_NAME: usize = 100;
const ROUTE_MAX: usize = 96;
const MAX_REPORTED_NAME: usize = 120;

pub(crate) fn new_group_name_valid(name: &str) -> bool {
    (1..=MAX_NEW_GROUP_NAME).contains(&name.len()) && visible_name(name)
}

fn visible_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.chars().any(|ch| {
            ch.is_control()
                || matches!(ch,
            '\u{061c}'|'\u{200e}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}

pub(crate) struct NewGroupMember {
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
}

pub(crate) struct CreateGroupRequest {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
    pub(crate) title: String,
    pub(crate) members: Vec<NewGroupMember>,
}

impl CreateGroupRequest {
    pub(super) fn valid(&self) -> bool {
        self.sequence != 0
            && self.scope != [0; 32]
            && new_group_name_valid(&self.title)
            && (1..=MAX_NEW_GROUP_MEMBERS).contains(&self.members.len())
            && self.members.iter().enumerate().all(|(index, m)| {
                m.peer != [0; 32]
                    && (29..=ROUTE_MAX).contains(&m.route.len())
                    && self.members[..index]
                        .iter()
                        .all(|earlier| earlier.peer != m.peer)
            })
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let scope = array(input)?;
        let mut budget = MAX_NEW_GROUP_NAME + MAX_NEW_GROUP_MEMBERS * ROUTE_MAX;
        let title = String::from_utf8(bytes(input, 1, MAX_NEW_GROUP_NAME, &mut budget)?)
            .map_err(|_| invalid())?;
        let len = usize::from(array::<1>(input)?[0]);
        if !(1..=MAX_NEW_GROUP_MEMBERS).contains(&len) {
            return Err(invalid());
        }
        let mut members = Vec::with_capacity(len);
        for _ in 0..len {
            members.push(NewGroupMember {
                peer: array(input)?,
                route: bytes(input, 29, ROUTE_MAX, &mut budget)?,
            });
        }
        let request = Self {
            sequence,
            scope,
            title,
            members,
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.scope)?;
        write_bytes(out, self.title.as_bytes())?;
        out.write_all(&[self.members.len() as u8])?;
        for member in &self.members {
            out.write_all(&member.peer)?;
            write_bytes(out, &member.route)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct CreatedGroupRoute {
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) subject: Option<(String, i64)>,
}

impl CreatedGroupRoute {
    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && (29..=ROUTE_MAX).contains(&self.route.len())
            && self.subject.as_ref().is_none_or(|(title, time)| {
                *time > 0 && title.len() <= MAX_REPORTED_NAME && visible_name(title)
            })
    }
}

#[derive(Clone)]
pub(crate) enum GroupCreateOutcome {
    NotStarted,
    PreviouslyAttempted,
    Created(CreatedGroupRoute),
    Unknown,
}

impl GroupCreateOutcome {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            1 => Ok(Self::NotStarted),
            2 => Ok(Self::PreviouslyAttempted),
            3 => {
                let peer = array(input)?;
                let mut budget = ROUTE_MAX + MAX_REPORTED_NAME;
                let route = bytes(input, 29, ROUTE_MAX, &mut budget)?;
                let subject = match array::<1>(input)?[0] {
                    0 => None,
                    1 => Some((
                        String::from_utf8(bytes(input, 1, MAX_REPORTED_NAME, &mut budget)?)
                            .map_err(|_| invalid())?,
                        i64::from_be_bytes(array(input)?),
                    )),
                    _ => return Err(invalid()),
                };
                let group = CreatedGroupRoute {
                    peer,
                    route,
                    subject,
                };
                group
                    .valid()
                    .then_some(Self::Created(group))
                    .ok_or_else(invalid)
            }
            4 => Ok(Self::Unknown),
            _ => Err(invalid()),
        }
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::NotStarted => out.write_all(&[1]),
            Self::PreviouslyAttempted => out.write_all(&[2]),
            Self::Created(group) if group.valid() => {
                out.write_all(&[3])?;
                out.write_all(&group.peer)?;
                write_bytes(out, &group.route)?;
                if let Some((title, time)) = &group.subject {
                    out.write_all(&[1])?;
                    write_bytes(out, title.as_bytes())?;
                    out.write_all(&time.to_be_bytes())?;
                } else {
                    out.write_all(&[0])?;
                }
                Ok(())
            }
            Self::Unknown => out.write_all(&[4]),
            _ => Err(invalid()),
        }
    }
}
