//! Bounded Group Info tickets for the local Store worker. No background
//! replay: an accepted write may commit even when its ticket is dropped.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, Store,
    group_info::{
        GroupDescription, GroupInfo, GroupInfoPatch, GroupInfoVersion, GroupTitle,
        SetGroupInfoOutcome, validate_scope,
    },
    groups::FixtureActorId,
};

enum OwnedDescription {
    Keep,
    Set(String),
    Clear,
}

pub(super) struct OwnedPatch {
    title: Option<String>,
    description: OwnedDescription,
}

impl OwnedPatch {
    fn from_validated(patch: GroupInfoPatch<'_>) -> Self {
        Self {
            title: match patch.title {
                GroupTitle::Keep => None,
                GroupTitle::Set(text) => Some(text.to_owned()),
            },
            description: match patch.description {
                GroupDescription::Keep => OwnedDescription::Keep,
                GroupDescription::Set(text) => OwnedDescription::Set(text.to_owned()),
                GroupDescription::Clear => OwnedDescription::Clear,
            },
        }
    }

    fn as_patch(&self) -> GroupInfoPatch<'_> {
        GroupInfoPatch {
            title: self
                .title
                .as_deref()
                .map_or(GroupTitle::Keep, GroupTitle::Set),
            description: match &self.description {
                OwnedDescription::Keep => GroupDescription::Keep,
                OwnedDescription::Set(text) => GroupDescription::Set(text),
                OwnedDescription::Clear => GroupDescription::Clear,
            },
        }
    }
}

pub(super) enum Request {
    Read(ConversationId, FixtureActorId, Reply<GroupInfo>),
    Set(
        FixtureActorId,
        GroupInfoVersion,
        OwnedPatch,
        Reply<SetGroupInfoOutcome>,
    ),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, viewer, reply) => {
                let _ = reply.send(store.fixture_group_info(chat, viewer));
            }
            Self::Set(actor, version, patch, reply) => {
                let _ = reply.send(store.set_fixture_group_info(actor, version, patch.as_patch()));
            }
        }
    }
}

impl LocalApplication {
    /// The ordered, fresh read to use after a dropped reply or stale edit.
    pub fn fixture_group_info(
        &self,
        chat: ConversationId,
        viewer: FixtureActorId,
    ) -> Result<Ticket<GroupInfo>> {
        validate_scope(chat)?;
        self.submit(|reply| Command::GroupInfo(Request::Read(chat, viewer, reply)))
    }

    pub fn set_fixture_group_info(
        &self,
        actor: FixtureActorId,
        version: GroupInfoVersion,
        patch: GroupInfoPatch<'_>,
    ) -> Result<Ticket<SetGroupInfoOutcome>> {
        version.validate_actor(actor)?;
        // Guard raw UTF-8 size and shape before making a queue-owned copy.
        let patch = patch.validated()?;
        self.submit(|reply| {
            Command::GroupInfo(Request::Set(
                actor,
                version,
                OwnedPatch::from_validated(patch),
                reply,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Error,
        application::{CAPACITY, Error as AppError},
        group_info::MAX_GROUP_DESCRIPTION_BYTES,
    };
    use std::sync::mpsc::sync_channel;

    #[test]
    fn bounded_admission_and_fifo_readback_after_dropped_save_across_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("group-info-actor");
        let app = LocalApplication::start(path.clone()).unwrap();
        let owner = FixtureActorId::new(1).unwrap();
        let chat = app
            .create_allocated_fixture_group("Initial", owner)
            .unwrap()
            .wait()
            .unwrap()
            .conversation();
        let baseline = app.fixture_group_info(chat, owner).unwrap().wait().unwrap();
        let version = baseline.edit.unwrap();
        let (resume, hold) = sync_channel(1);
        let (reached, entered) = sync_channel(1);
        app.commands
            .as_ref()
            .unwrap()
            .send(Command::Hold(hold, reached))
            .unwrap();
        entered.recv().unwrap();
        for _ in 0..CAPACITY {
            drop(app.fixture_group_info(chat, owner).unwrap());
        }

        let oversize = "z".repeat(MAX_GROUP_DESCRIPTION_BYTES + 1);
        assert!(matches!(
            app.set_fixture_group_info(
                owner,
                version,
                GroupInfoPatch {
                    title: GroupTitle::Keep,
                    description: GroupDescription::Set(&oversize),
                }
            ),
            Err(AppError::Local(Error::Invalid("fixture group description")))
        ));
        let patch = GroupInfoPatch {
            title: GroupTitle::Set("Saved title"),
            description: GroupDescription::Set("Saved local note"),
        };
        assert!(matches!(
            app.set_fixture_group_info(owner, version, patch),
            Err(AppError::QueueFull)
        ));
        resume.send(()).unwrap();
        app.close().unwrap();

        let app = LocalApplication::start(path.clone()).unwrap();
        assert_eq!(
            app.fixture_group_info(chat, owner).unwrap().wait().unwrap(),
            baseline
        );
        drop(app.set_fixture_group_info(owner, version, patch).unwrap());
        let readback = app.fixture_group_info(chat, owner).unwrap().wait().unwrap();
        assert_eq!(readback.title, "Saved title");
        assert_eq!(readback.description.as_deref(), Some("Saved local note"));
        assert_eq!(
            app.set_fixture_group_info(owner, version, patch)
                .unwrap()
                .wait()
                .unwrap(),
            SetGroupInfoOutcome::Stale
        );
        app.close().unwrap();

        let reopened = LocalApplication::start(path).unwrap();
        assert_eq!(
            reopened
                .fixture_group_info(chat, owner)
                .unwrap()
                .wait()
                .unwrap(),
            readback
        );
        reopened.close().unwrap();
    }
}
