//! Bind native delegates to the existing serial local owner, never a store.
use std::rc::Rc;

use wasabi_application::{
    desktop::{DesktopAccess, DesktopAccount, DesktopSnapshot},
    local_workspace::bridge::{PageResult, WorkspaceClient},
};

use super::{OpenedConversation, ReadSelectedPage, SavedInboxPort};

impl SavedInboxPort {
    /// Only usable by a composition owner with an admitted local workspace
    /// and its exact actor-issued initial page. Nothing is opened here.
    pub fn for_workspace(actor: WorkspaceClient) -> Self {
        let list_actor = actor.clone();
        let read_actor = actor.clone();
        let read: ReadSelectedPage = Rc::new(move |ticket, request| {
            let request = read_actor.read(ticket, request);
            Box::pin(async move {
                match request.ok()?.await.ok()? {
                    PageResult::Current(page) => Some(page),
                    PageResult::StaleSelection => None,
                }
            })
        });
        Self {
            list: Rc::new(move |after| {
                let request = list_actor.list(after);
                Box::pin(async move { request.ok()?.await.ok()?.ok() })
            }),
            open: Rc::new(move |choice, expected| {
                let request = expected.checked_successor().and_then(|revision| {
                    actor.open(choice).ok().map(|pending| (revision, pending))
                });
                let read = read.clone();
                Box::pin(async move {
                    let (revision, pending) = request?;
                    let mount = pending.await.ok()?.ok()?;
                    let scope = mount.scope()?;
                    Some(OpenedConversation {
                        mount,
                        snapshot: DesktopSnapshot {
                            revision,
                            access: DesktopAccess::SavedInbox {
                                account: DesktopAccount {
                                    account: scope.account,
                                    generation: scope.generation,
                                },
                                selected: Some(scope.chat),
                            },
                        },
                        read,
                    })
                })
            }),
            owner: None,
        }
    }
}
